//! Shared shader generation: a typed expression layer, the WGSL/MSL text backend, and the
//! specialised fragment logic used by every dialect.

use std::fmt::Write;

use crate::NativeFeatures;
use crate::key::{AlphaTest, Coordinate, Key, Stage, field, selectors};

const UNIFORMS_WGSL: &str = "struct Uniforms {
    colours: array<vec4<i32>, 4>,
    constants: array<vec4<i32>, 4>,
    matrices: array<vec4<i32>, 6>,
    coord_sizes: array<vec4<f32>, 8>,
    map_sizes: array<vec4<f32>, 8>,
    alpha_refs: vec4<i32>,
    fog_params: vec4<f32>,
    fog_z: vec4<i32>,
    fog_colour: vec4<i32>,
    z_offset: vec4<i32>,
}

@group(0) @binding(0) var<uniform> u: Uniforms;
";

pub(crate) const ZERO_NAN_WGSL: &str = "fn zero_nan(value: f32) -> f32 {\n    let magnitude = bitcast<u32>(value) & 0x7fffffffu;\n    return select(value, 0.0, magnitude > 0x7f800000u);\n}\n\n";

pub(crate) const COORD_HELPERS_WGSL: &str = "fn coord24(coord: vec2<i32>) -> vec2<i32> {
    return (coord << vec2<u32>(8u)) >> vec2<u32>(8u);
}

fn regular_texels(stq: vec3<f32>, size: vec2<f32>) -> vec2<f32> {
    var st = stq.xy;
    if (stq.z != 0.0) {
        st /= stq.z;
    }
    return st * size;
}

";

/// The per-vertex values a pixel shader reads: a mask of the two rasterized colours and a
/// mask of the eight texture coordinates. Vertex inputs and outputs keep their locations
/// (colour `i` at 1 + `i` in and `i` out, coordinate `i` at 3 + `i` in and 2 + `i` out)
/// whichever are present.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VertexInputs {
    pub rasters: u8,
    pub coords: u8,
}

impl VertexInputs {
    /// Every colour and coordinate: the interface of [`enhanced_efb_wgsl`] and the XF shader.
    pub const ALL: Self = Self {
        rasters: 3,
        coords: 0xff,
    };

    /// The values `key`'s pixel shader reads.
    pub fn of(key: &Key) -> Self {
        vertex_inputs(key)
    }

    pub fn union(self, other: Self) -> Self {
        Self {
            rasters: self.rasters | other.rasters,
            coords: self.coords | other.coords,
        }
    }

    pub(crate) fn raster(self, index: usize) -> bool {
        self.rasters & (1 << index) != 0
    }

    pub(crate) fn coord(self, index: usize) -> bool {
        self.coords & (1 << index) != 0
    }
}

pub(crate) fn reads_raster(key: &Key, index: u8) -> bool {
    key.stages
        .iter()
        .any(|stage| stage.raster.is_some_and(|(channel, _)| channel == index))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct UsedMaps {
    pub maps: u8,
    pub coords: u8,
}

pub(crate) fn used_maps_and_coords(key: &Key) -> UsedMaps {
    let mut maps = 0u8;
    let mut coords = 0u8;
    for sample in key.indirect.iter().flatten() {
        maps |= 1 << sample.map;
        if let Some(coord) = sample.coord {
            coords |= 1 << coord;
        }
    }
    for stage in &key.stages {
        if let Some(texture) = stage.texture {
            maps |= 1 << texture;
        }
        if let Some(source) = stage.coord.as_ref().and_then(|coord| coord.source) {
            coords |= 1 << source;
        }
    }
    UsedMaps { maps, coords }
}

pub fn vertex_inputs(key: &Key) -> VertexInputs {
    let used = used_maps_and_coords(key);
    let rasters = u8::from(reads_raster(key, 0)) | (u8::from(reads_raster(key, 1)) << 1);
    VertexInputs {
        rasters,
        coords: used.coords,
    }
}

pub fn writes_frag_depth(key: &Key, efb: EfbOutput) -> bool {
    key.z_texture.is_some() || efb.truncate_depth || efb.colour_from_depth
}

/// Extra output conversion for a draw targeting the embedded framebuffer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct EfbOutput {
    /// BP pixel format, or None for unmodified combiner output.
    pub format: Option<u8>,
    pub constant_alpha: bool,
    pub truncate_depth: bool,
    pub colour_from_depth: bool,
    pub logic_constant: Option<u8>,
    pub invert_source: bool,
    /// The logic operation of source and destination bits, or 0. Only MSL applies it here;
    /// elsewhere the pipeline does ([`logic_colour`]).
    pub logic: u8,
    /// `format` is the other 24-bit format than the draw's: the source's 24 bits go to the
    /// channels that hold them there (02b-drawing section 8).
    pub repack: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ModuleOptions {
    pub efb: EfbOutput,
    pub anisotropy: u8,
    pub anisotropic_maps: u8,
    pub multisampled: bool,
    pub replacements: bool,
    pub inputs: VertexInputs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TextDialect {
    Wgsl,
    Msl,
}

pub(crate) fn interface_text(
    out: &mut String,
    dialect: TextDialect,
    multisampled: bool,
    inputs: VertexInputs,
) {
    if dialect == TextDialect::Wgsl {
        out.push_str("\nstruct VertexIn {\n    @location(0) position: vec4<f32>,\n");
        for index in 0..2 {
            if inputs.raster(index) {
                let _ = writeln!(
                    out,
                    "    @location({}) raster{index}: vec4<f32>,",
                    index + 1
                );
            }
        }
        for index in 0..8 {
            if inputs.coord(index) {
                let _ = writeln!(out, "    @location({}) stq{index}: vec3<f32>,", index + 3);
            }
        }
        out.push_str("}\n");
        vertex_output_text(out, dialect, multisampled, inputs);
        out.push_str("\n@vertex\nfn vs_main(in: VertexIn) -> VertexOut {\n");
        out.push_str("    var out: VertexOut;\n    out.position = in.position;\n");
        for index in 0..2 {
            if inputs.raster(index) {
                let _ = writeln!(out, "    out.raster{index} = in.raster{index};");
            }
        }
        for index in 0..8 {
            if inputs.coord(index) {
                let _ = writeln!(out, "    out.stq{index} = in.stq{index};");
            }
        }
        if multisampled {
            out.push_str("    out.sample_depth = out.position.z / out.position.w;\n");
        }
        out.push_str("    return out;\n}\n\n");
        return;
    }
    out.push_str("\nstruct VertexIn {\n    float4 position [[attribute(0)]];\n");
    for index in 0..2 {
        if inputs.raster(index) {
            let _ = writeln!(
                out,
                "    float4 raster{index} [[attribute({})]];",
                index + 1
            );
        }
    }
    for index in 0..8 {
        if inputs.coord(index) {
            let _ = writeln!(out, "    float3 stq{index} [[attribute({})]];", index + 3);
        }
    }
    out.push_str("};\n");
    vertex_output_text(out, dialect, multisampled, inputs);
    out.push_str("\nvertex VertexOut vs_main(VertexIn in [[stage_in]]) {\n");
    out.push_str("    VertexOut out;\n    out.position = in.position;\n");
    for index in 0..2 {
        if inputs.raster(index) {
            let _ = writeln!(out, "    out.raster{index} = in.raster{index};");
        }
    }
    for index in 0..8 {
        if inputs.coord(index) {
            let _ = writeln!(out, "    out.stq{index} = in.stq{index};");
        }
    }
    if multisampled {
        out.push_str("    out.sample_depth = out.position.z / out.position.w;\n");
    }
    out.push_str("    return out;\n}\n\n");
}

fn vertex_output_text(
    out: &mut String,
    dialect: TextDialect,
    multisampled: bool,
    inputs: VertexInputs,
) {
    if dialect == TextDialect::Wgsl {
        out.push_str("\nstruct VertexOut {\n    @builtin(position) position: vec4<f32>,\n");
        for index in 0..2 {
            if inputs.raster(index) {
                let _ = writeln!(
                    out,
                    "    @location({index}) @interpolate(linear) raster{index}: vec4<f32>,"
                );
            }
        }
        for index in 0..8 {
            if inputs.coord(index) {
                let _ = writeln!(
                    out,
                    "    @location({}) @interpolate(perspective) stq{index}: vec3<f32>,",
                    index + 2
                );
            }
        }
        if multisampled {
            out.push_str("    @location(10) @interpolate(linear, sample) sample_depth: f32,\n");
        }
        out.push_str("}\n");
        return;
    }
    out.push_str("\nstruct VertexOut {\n    float4 position [[position]];\n");
    for index in 0..2 {
        if inputs.raster(index) {
            let _ = writeln!(
                out,
                "    float4 raster{index} [[center_no_perspective, user(locn{index})]];"
            );
        }
    }
    for index in 0..8 {
        if inputs.coord(index) {
            let _ = writeln!(
                out,
                "    float3 stq{index} [[center_perspective, user(locn{})]];",
                index + 2
            );
        }
    }
    if multisampled {
        out.push_str("    float sample_depth [[sample_no_perspective, user(locn10)]];\n");
    }
    out.push_str("};\n");
}

// Shared fragment logic and the two emitters.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Boolean,
    I32,
    U32,
    F32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ty {
    pub scalar: Kind,
    pub width: u8,
}

pub(crate) fn ty(scalar: Kind, width: u8) -> Ty {
    Ty { scalar, width }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Val {
    pub ty: Ty,
    pub text: String,
    pub id: u32,
}

impl Default for Ty {
    fn default() -> Self {
        ty(Kind::I32, 1)
    }
}

impl Val {
    pub(crate) fn text(ty: Ty, text: String) -> Self {
        Self { ty, text, id: 0 }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Var {
    pub ty: Ty,
    pub text: String,
    pub id: u32,
}

impl Var {
    pub(crate) fn text(ty: Ty, text: String) -> Self {
        Self { ty, text, id: 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UniformField {
    Colours,
    Constants,
    Matrices,
    CoordSizes,
    MapSizes,
    AlphaRefs,
    FogParams,
    FogZ,
    FogColour,
    ZOffset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UtilityDefault {
    Bool(bool),
    U32(u32),
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LoopToken {
    pub header: u32,
    pub next: u32,
    pub merge: u32,
}

pub(crate) trait Emit {
    fn type_name(&self, t: Ty) -> String;
    fn line(&mut self, text: &str);
    fn paren(&mut self, v: Val) -> Val;
    fn bool_const(&mut self, value: bool) -> Val;
    fn i32_const(&mut self, value: i32) -> Val;
    fn u32_const(&mut self, value: u32) -> Val;
    fn i32_hex(&mut self, value: u32) -> Val;
    fn f32_const(&mut self, value: f32) -> Val;
    fn f32_from_int(&mut self, value: u32) -> Val;
    fn vec_splat(&mut self, scalar: Kind, width: u8, v: Val) -> Val;
    fn vec_make(&mut self, t: Ty, parts: &[Val]) -> Val;
    fn vec_compact(&mut self, t: Ty, parts: &[Val]) -> Val;
    fn copy_vec(&mut self, t: Ty, v: Val) -> Val;
    fn swizzle(&mut self, v: Val, letters: &str) -> Val;
    fn component(&mut self, v: Val, letter: char) -> Val;
    fn component_at(&mut self, v: Val, index: u32) -> Val;
    fn component_rgba_at(&mut self, v: Val, index: u32) -> Val;
    fn swizzle_packed(&mut self, v: Val, swap: u8) -> Val;
    fn cast_to_f32(&mut self, v: Val) -> Val;
    fn cast_to_i32(&mut self, v: Val) -> Val;
    /// `cast_to_i32` for a value known to be finite and well inside the i32 range, such as a
    /// rounded unit-range sample times 255. Languages whose conversion has undefined
    /// out-of-range results may then convert directly.
    fn bounded_to_i32(&mut self, v: Val) -> Val {
        self.cast_to_i32(v)
    }
    fn cast_s32_to_u32(&mut self, v: Val) -> Val;
    fn negated_as_u32(&mut self, v: Val) -> Val;
    fn binary(&mut self, op: &str, a: Val, b: Val) -> Val;
    fn add(&mut self, a: Val, b: Val) -> Val {
        self.binary("+", a, b)
    }
    fn sub(&mut self, a: Val, b: Val) -> Val {
        self.binary("-", a, b)
    }
    fn mul(&mut self, a: Val, b: Val) -> Val {
        self.binary("*", a, b)
    }
    fn scale_vec(&mut self, a: Val, b: Val) -> Val {
        self.mul(a, b)
    }
    fn div(&mut self, a: Val, b: Val) -> Val {
        self.binary("/", a, b)
    }
    fn rem(&mut self, a: Val, b: Val) -> Val {
        self.binary("%", a, b)
    }
    fn normalize_depth(&mut self, z: Val) -> Val;
    fn bit_and(&mut self, a: Val, b: Val) -> Val {
        self.binary("&", a, b)
    }
    fn bit_or(&mut self, a: Val, b: Val) -> Val {
        self.binary("|", a, b)
    }
    fn bit_or_list(&mut self, parts: &[Val]) -> Val;
    fn shl(&mut self, a: Val, b: Val) -> Val;
    fn shr(&mut self, a: Val, b: Val) -> Val;
    fn cmp(&mut self, op: &str, a: Val, b: Val) -> Val;
    fn logical(&mut self, op: &str, a: Val, b: Val) -> Val;
    fn logical_not(&mut self, v: Val) -> Val;
    fn select(&mut self, on_false: Val, on_true: Val, condition: Val) -> Val;
    fn clamp(&mut self, x: Val, lo: Val, hi: Val) -> Val;
    fn min(&mut self, a: Val, b: Val) -> Val;
    fn max(&mut self, a: Val, b: Val) -> Val;
    fn floor(&mut self, x: Val) -> Val;
    fn round(&mut self, x: Val) -> Val;
    fn exp2(&mut self, x: Val) -> Val;
    fn dot(&mut self, a: Val, b: Val) -> Val;
    fn zero_nan(&mut self, x: Val) -> Val;
    fn coord24(&mut self, x: Val) -> Val;
    fn regular_texels(&mut self, stq: Val, size: Val) -> Val;
    fn dpdx(&mut self, x: Val) -> Val;
    fn dpdy(&mut self, x: Val) -> Val;
    fn texture_size(&mut self, map: u8, replacement: bool, explicit_level: bool) -> Val;
    fn float_to_u32(&mut self, value: Val) -> Val;
    fn lod16(&mut self, dx: Val, dy: Val, divisor: Val, scale: Val, bias: Val, mode: Val) -> Val;
    fn quantized_sample(&mut self, map: u8, uv: Val, lod: Val, mode: Val) -> Val;
    fn sample_level(&mut self, map: u8, replacement: bool, uv: Val) -> Val;
    fn sample_direct(&mut self, map: u8, uv: Val, first: Val, second: Val) -> Val;
    fn anisotropic(&mut self, map: u8, uv: Val, dx: Val, dy: Val, anisotropy: u8, size: Val)
    -> Val;
    fn uniform(&mut self, field_name: UniformField, index: Option<u32>) -> Val;
    fn input_raster(&mut self, index: u8) -> Val;
    fn input_stq(&mut self, index: u8) -> Val;
    fn input_position_z(&mut self) -> Val;
    fn input_sample_depth(&mut self) -> Val;
    fn let_value(&mut self, name: &str, value: Val) -> Val;
    fn declare_var(&mut self, name: &str, t: Ty, init: Option<Val>) -> Var;
    fn load_var(&mut self, v: &Var) -> Val;
    fn assign_var(&mut self, v: &Var, value: Val);
    fn add_assign(&mut self, v: &Var, value: Val);
    fn set_component(&mut self, v: &Var, letter: char, value: Val);
    fn comment(&mut self, text: &str);
    fn block_start(&mut self);
    fn block_end(&mut self);
    fn if_start(&mut self, condition: Val);
    fn else_if_start(&mut self);
    fn else_if_cond(&mut self, condition: Val);
    fn else_start(&mut self);
    fn end_if(&mut self);
    fn discard_always(&mut self);
    fn discard(&mut self);
    fn return_outputs(&mut self, colour: Val, depth: Option<Val>);
    fn logic_op(&self) -> u8;
    fn dual_source(&self) -> bool;
    fn declare_dual(&mut self);
    fn store_secondary(&mut self, value: Val);
    fn logic_previous(&mut self) -> Val;
    fn logic_xor(&mut self, a: Val, b: Val) -> Val;

    /// The absolute value of a float, componentwise.
    fn abs(&mut self, x: Val) -> Val;
    fn utility_pow(&mut self, x: Val, exponent: Val) -> Val;
    fn utility_load(&mut self, binding: u8, at: Val, sample: Option<Val>) -> Val;
    fn utility_sample(&mut self, binding: u8, uv: Val, explicit: bool) -> Val;
    /// One channel of the four texels a linear sample at `uv` would blend, in the order
    /// bottom left, bottom right, top right, top left.
    fn utility_gather(&mut self, binding: u8, uv: Val, channel: u8) -> Val;
    fn present_height(&mut self) -> Val;
    fn utility_dimensions(&mut self, binding: u8, msaa: bool) -> Val;
    fn utility_samples(&mut self) -> Val;
    fn copy_depth(&mut self, at: Val) -> Val;
    fn copy_signed_min(&mut self, x: Val, y: Val) -> Val;
    fn utility_constant(&mut self, index: u32, name: &str, default: UtilityDefault) -> Val;
    fn gamma_bitcast(&mut self, bits: Val) -> Val;
    /// The bits of a float, componentwise.
    fn float_bits(&mut self, value: Val) -> Val;
    fn utility_vertex_output(&mut self, position: Val, uv: Option<Val>);
    /// Opens a loop that runs while `counter` (named `name` in text dialects) is below `limit`.
    fn loop_begin(&mut self, counter: &Var, name: &str, limit: Val) -> LoopToken;
    fn loop_increment_begin(&mut self, token: &LoopToken);
    fn loop_increment_end(&mut self, token: &LoopToken);

    fn konst_value(&mut self, select_: u8, colour: bool) -> Val {
        match select_ {
            0..=7 => {
                let value = [255, 223, 191, 159, 128, 96, 64, 32][usize::from(select_)];
                if colour {
                    let c = self.i32_const(value);
                    self.vec_splat(Kind::I32, 3, c)
                } else {
                    self.i32_const(value)
                }
            }
            12..=15 => {
                if !colour {
                    return self.i32_const(0);
                }
                let constants =
                    self.uniform(UniformField::Constants, Some(u32::from(select_ - 12)));
                let c = self.swizzle(constants, "rgb");
                self.copy_vec(ty(Kind::I32, 3), c)
            }
            16..=31 => {
                let index = u32::from((select_ - 16) % 4);
                let constants = self.uniform(UniformField::Constants, Some(index));
                let c = self.component_rgba_at(constants, u32::from((select_ - 16) / 4));
                if colour {
                    self.vec_splat(Kind::I32, 3, c)
                } else {
                    c
                }
            }
            _ => {
                if colour {
                    let c = self.i32_const(0);
                    self.vec_splat(Kind::I32, 3, c)
                } else {
                    self.i32_const(0)
                }
            }
        }
    }
}

pub(crate) struct TextEmitter {
    out: String,
    dialect: TextDialect,
    indent: usize,
    pub dual_source: bool,
    pub logic_op: u8,
    pub ordered_fetch: bool,
}

impl TextEmitter {
    pub(crate) fn new(dialect: TextDialect, indent: usize) -> Self {
        Self {
            out: String::new(),
            dialect,
            indent,
            dual_source: false,
            logic_op: 0,
            ordered_fetch: false,
        }
    }

    pub(crate) fn finish(self) -> String {
        self.out
    }

    pub(crate) fn push_raw(&mut self, text: &str) {
        self.out.push_str(text);
    }

    pub(crate) fn set_indent(&mut self, indent: usize) {
        self.indent = indent;
    }

    fn bitcast(&self, t: Ty, value: Val) -> Val {
        let name = self.type_name(t);
        let cast = if self.dialect == TextDialect::Wgsl {
            "bitcast"
        } else {
            "as_type"
        };
        Val::text(t, format!("{cast}<{name}>({})", value.text))
    }

    fn format_f32(value: f32) -> String {
        let printed = format!("{value}");
        if !printed.contains(['.', 'e', 'E']) {
            format!("{printed}.0")
        } else {
            printed
        }
    }

    fn type_name_wgsl(&self, t: Ty) -> String {
        let scalar = match t.scalar {
            Kind::Boolean => "bool",
            Kind::I32 => "i32",
            Kind::U32 => "u32",
            Kind::F32 => "f32",
        };
        if t.width == 1 {
            scalar.to_owned()
        } else {
            format!("vec{}<{scalar}>", t.width)
        }
    }
}

impl Emit for TextEmitter {
    fn type_name(&self, t: Ty) -> String {
        if self.dialect == TextDialect::Wgsl {
            return self.type_name_wgsl(t);
        }
        let scalar = match t.scalar {
            Kind::Boolean => "bool",
            Kind::I32 => "int",
            Kind::U32 => "uint",
            Kind::F32 => "float",
        };
        if t.width == 1 {
            scalar.to_owned()
        } else {
            format!("{scalar}{}", t.width)
        }
    }

    fn line(&mut self, text: &str) {
        for _ in 0..self.indent {
            self.out.push(' ');
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn paren(&mut self, v: Val) -> Val {
        Val::text(v.ty, format!("({})", v.text))
    }

    fn bool_const(&mut self, value: bool) -> Val {
        Val::text(
            ty(Kind::Boolean, 1),
            if value { "true" } else { "false" }.into(),
        )
    }

    fn i32_const(&mut self, value: i32) -> Val {
        Val::text(ty(Kind::I32, 1), format!("{value}"))
    }

    fn u32_const(&mut self, value: u32) -> Val {
        Val::text(ty(Kind::U32, 1), format!("{value}u"))
    }

    fn i32_hex(&mut self, value: u32) -> Val {
        Val::text(ty(Kind::I32, 1), format!("0x{value:x}"))
    }

    fn f32_const(&mut self, value: f32) -> Val {
        Val::text(ty(Kind::F32, 1), Self::format_f32(value))
    }

    fn f32_from_int(&mut self, value: u32) -> Val {
        Val::text(ty(Kind::F32, 1), format!("{value}.0"))
    }

    fn vec_splat(&mut self, scalar: Kind, width: u8, v: Val) -> Val {
        let t = ty(scalar, width);
        let name = self.type_name(t);
        Val::text(t, format!("{name}({})", v.text))
    }

    fn vec_make(&mut self, t: Ty, parts: &[Val]) -> Val {
        let name = self.type_name(t);
        let body = parts
            .iter()
            .map(|part| part.text.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Val::text(t, format!("{name}({body})"))
    }

    fn vec_compact(&mut self, t: Ty, parts: &[Val]) -> Val {
        let name = self.type_name(t);
        let body = parts
            .iter()
            .map(|part| part.text.as_str())
            .collect::<Vec<_>>()
            .join(",");
        Val::text(t, format!("{name}({body})"))
    }

    fn copy_vec(&mut self, t: Ty, v: Val) -> Val {
        let name = self.type_name(t);
        Val::text(t, format!("{name}({})", v.text))
    }

    fn swizzle(&mut self, v: Val, letters: &str) -> Val {
        let t = ty(v.ty.scalar, letters.len() as u8);
        Val::text(t, format!("{}.{letters}", v.text))
    }

    fn component(&mut self, v: Val, letter: char) -> Val {
        let t = ty(v.ty.scalar, 1);
        Val::text(t, format!("{}.{letter}", v.text))
    }

    fn component_at(&mut self, v: Val, index: u32) -> Val {
        let t = ty(v.ty.scalar, 1);
        let letter = b"xyzw"[index as usize] as char;
        Val::text(t, format!("{}.{letter}", v.text))
    }

    fn component_rgba_at(&mut self, v: Val, index: u32) -> Val {
        let t = ty(v.ty.scalar, 1);
        let letter = b"rgba"[index as usize] as char;
        Val::text(t, format!("{}.{letter}", v.text))
    }

    fn swizzle_packed(&mut self, v: Val, swap: u8) -> Val {
        let mut letters = String::new();
        for index in 0..4 {
            let letter = b"rgba"[((swap >> (2 * index)) & 3) as usize] as char;
            letters.push(letter);
        }
        let t = ty(v.ty.scalar, 4);
        Val::text(t, format!("{}.{letters}", v.text))
    }

    fn cast_to_f32(&mut self, v: Val) -> Val {
        let t = ty(Kind::F32, v.ty.width);
        if self.dialect == TextDialect::Wgsl {
            let text = if v.ty.width == 1 {
                format!("f32({})", v.text)
            } else {
                format!("vec{}<f32>({})", v.ty.width, v.text)
            };
            return Val::text(t, text);
        }
        let text = if v.ty.width == 1 {
            format!("float({})", v.text)
        } else {
            format!("float{}({})", v.ty.width, v.text)
        };
        Val::text(t, text)
    }

    fn cast_to_i32(&mut self, v: Val) -> Val {
        let t = ty(Kind::I32, v.ty.width);
        if self.dialect == TextDialect::Wgsl {
            let text = if v.ty.width == 1 {
                format!("i32({})", v.text)
            } else {
                format!("vec{}<i32>({})", v.ty.width, v.text)
            };
            return Val::text(t, text);
        }
        let text = if v.ty.width == 1 {
            format!("float_to_int({})", v.text)
        } else {
            format!("float_to_int{}({})", v.ty.width, v.text)
        };
        Val::text(t, text)
    }

    fn cast_s32_to_u32(&mut self, v: Val) -> Val {
        let t = ty(Kind::U32, v.ty.width);
        if self.dialect == TextDialect::Wgsl {
            let text = if v.ty.width == 1 {
                format!("u32({})", v.text)
            } else {
                format!("vec{}<u32>({})", v.ty.width, v.text)
            };
            return Val::text(t, text);
        }
        let text = if v.ty.width == 1 {
            format!("uint({})", v.text)
        } else {
            format!("uint{}({})", v.ty.width, v.text)
        };
        Val::text(t, text)
    }

    fn negated_as_u32(&mut self, v: Val) -> Val {
        let t = ty(Kind::U32, 1);
        if self.dialect == TextDialect::Wgsl {
            Val::text(t, format!("u32(-{})", v.text))
        } else {
            Val::text(t, format!("0u - uint({})", v.text))
        }
    }

    fn binary(&mut self, op: &str, a: Val, b: Val) -> Val {
        let width = a.ty.width.max(b.ty.width);
        Val::text(
            ty(a.ty.scalar, width),
            format!("{} {op} {}", a.text, b.text),
        )
    }

    fn scale_vec(&mut self, a: Val, b: Val) -> Val {
        if self.dialect == TextDialect::Msl && a.ty.width > 1 {
            return Val::text(
                ty(a.ty.scalar, a.ty.width),
                format!("imul({}, {})", a.text, b.text),
            );
        }
        self.mul(a, b)
    }

    fn normalize_depth(&mut self, z: Val) -> Val {
        match self.dialect {
            TextDialect::Wgsl => {
                let f = self.cast_to_f32(z);
                let d = self.f32_const(16777215.0);
                self.div(f, d)
            }
            TextDialect::Msl => Val::text(ty(Kind::F32, 1), format!("normalize_depth({})", z.text)),
        }
    }

    fn bit_or_list(&mut self, parts: &[Val]) -> Val {
        let text = parts
            .iter()
            .map(|part| part.text.as_str())
            .collect::<Vec<_>>()
            .join(" | ");
        Val::text(parts[0].ty, text)
    }

    fn shl(&mut self, a: Val, b: Val) -> Val {
        let text = if self.dialect == TextDialect::Wgsl {
            format!("{} << {}", a.text, b.text)
        } else {
            format!("shl({}, {})", a.text, b.text)
        };
        Val::text(a.ty, text)
    }

    fn shr(&mut self, a: Val, b: Val) -> Val {
        let text = if self.dialect == TextDialect::Wgsl {
            format!("{} >> {}", a.text, b.text)
        } else {
            format!("shr({}, {})", a.text, b.text)
        };
        Val::text(a.ty, text)
    }

    fn cmp(&mut self, op: &str, a: Val, b: Val) -> Val {
        let width = a.ty.width.max(b.ty.width);
        Val::text(
            ty(Kind::Boolean, width),
            format!("{} {op} {}", a.text, b.text),
        )
    }

    fn logical(&mut self, op: &str, a: Val, b: Val) -> Val {
        let width = a.ty.width.max(b.ty.width);
        Val::text(
            ty(Kind::Boolean, width),
            format!("{} {op} {}", a.text, b.text),
        )
    }

    fn logical_not(&mut self, v: Val) -> Val {
        Val::text(v.ty, format!("!({})", v.text))
    }

    fn select(&mut self, on_false: Val, on_true: Val, condition: Val) -> Val {
        Val::text(
            on_false.ty,
            format!(
                "select({}, {}, {})",
                on_false.text, on_true.text, condition.text
            ),
        )
    }

    fn clamp(&mut self, x: Val, lo: Val, hi: Val) -> Val {
        Val::text(x.ty, format!("clamp({}, {}, {})", x.text, lo.text, hi.text))
    }

    fn min(&mut self, a: Val, b: Val) -> Val {
        Val::text(a.ty, format!("min({}, {})", a.text, b.text))
    }

    fn max(&mut self, a: Val, b: Val) -> Val {
        Val::text(a.ty, format!("max({}, {})", a.text, b.text))
    }

    fn floor(&mut self, x: Val) -> Val {
        Val::text(x.ty, format!("floor({})", x.text))
    }

    fn round(&mut self, x: Val) -> Val {
        let name = if self.dialect == TextDialect::Wgsl {
            "round"
        } else {
            "rint"
        };
        Val::text(x.ty, format!("{name}({})", x.text))
    }

    fn exp2(&mut self, x: Val) -> Val {
        Val::text(x.ty, format!("exp2({})", x.text))
    }

    fn dot(&mut self, a: Val, b: Val) -> Val {
        let name = if a.ty.scalar == Kind::I32 && self.dialect == TextDialect::Msl {
            "idot"
        } else {
            "dot"
        };
        Val::text(
            ty(a.ty.scalar, 1),
            format!("{name}({}, {})", a.text, b.text),
        )
    }

    fn zero_nan(&mut self, x: Val) -> Val {
        Val::text(ty(Kind::F32, 1), format!("zero_nan({})", x.text))
    }

    fn coord24(&mut self, x: Val) -> Val {
        Val::text(ty(Kind::I32, 2), format!("coord24({})", x.text))
    }

    fn regular_texels(&mut self, stq: Val, size: Val) -> Val {
        Val::text(
            ty(Kind::F32, 2),
            format!("regular_texels({}, {})", stq.text, size.text),
        )
    }

    fn dpdx(&mut self, x: Val) -> Val {
        let name = if self.dialect == TextDialect::Wgsl {
            "dpdxCoarse"
        } else {
            "dfdx"
        };
        Val::text(x.ty, format!("{name}({})", x.text))
    }

    fn dpdy(&mut self, x: Val) -> Val {
        let name = if self.dialect == TextDialect::Wgsl {
            "dpdyCoarse"
        } else {
            "dfdy"
        };
        Val::text(x.ty, format!("{name}({})", x.text))
    }

    fn texture_size(&mut self, map: u8, replacement: bool, explicit_level: bool) -> Val {
        let t = ty(Kind::F32, 2);
        let name = if replacement { "replacement" } else { "map" };
        if self.dialect == TextDialect::Wgsl {
            let text = if explicit_level {
                format!("vec2<f32>(textureDimensions({name}{map}, 0))")
            } else {
                format!("vec2<f32>(textureDimensions({name}{map}))")
            };
            return Val::text(t, text);
        }
        Val::text(
            t,
            format!("float2({name}{map}.get_width(), {name}{map}.get_height())"),
        )
    }

    fn float_to_u32(&mut self, value: Val) -> Val {
        self.cast_s32_to_u32(value)
    }

    fn lod16(&mut self, dx: Val, dy: Val, divisor: Val, scale: Val, bias: Val, mode: Val) -> Val {
        Val::text(
            ty(Kind::I32, 1),
            format!(
                "lod16({}, {}, {}, {}, {}, {})",
                dx.text, dy.text, divisor.text, scale.text, bias.text, mode.text
            ),
        )
    }

    fn quantized_sample(&mut self, map: u8, uv: Val, lod: Val, mode: Val) -> Val {
        Val::text(
            ty(Kind::F32, 4),
            format!(
                "sample_lod(map{map}, sampler{map}, min{map}, {}, {}, {})",
                uv.text, lod.text, mode.text
            ),
        )
    }

    fn sample_level(&mut self, map: u8, replacement: bool, uv: Val) -> Val {
        let t = ty(Kind::F32, 4);
        let name = if replacement { "replacement" } else { "map" };
        if self.dialect == TextDialect::Wgsl {
            return Val::text(
                t,
                format!(
                    "textureSampleLevel({name}{map}, sampler{map}, {}, 0.0)",
                    uv.text
                ),
            );
        }
        Val::text(
            t,
            format!("{name}{map}.sample(sampler{map}, {}, level(0.0))", uv.text),
        )
    }

    fn sample_direct(&mut self, map: u8, uv: Val, first: Val, second: Val) -> Val {
        if self.dialect == TextDialect::Wgsl {
            return Val::text(
                ty(Kind::F32, 4),
                format!(
                    "sample_direct{map}({}, {}, {})",
                    uv.text, first.text, second.text
                ),
            );
        }
        Val::text(
            ty(Kind::F32, 4),
            format!(
                "sample_direct{map}({}, {}, {}, u, map{map}, sampler{map}, min{map}, replacement{map})",
                uv.text, first.text, second.text
            ),
        )
    }

    fn anisotropic(
        &mut self,
        map: u8,
        uv: Val,
        dx: Val,
        dy: Val,
        anisotropy: u8,
        size: Val,
    ) -> Val {
        Val::text(
            ty(Kind::F32, 4),
            format!(
                "anisotropic(map{map}, sampler{map}, {}, {}, {}, {anisotropy}.0, {})",
                uv.text, dx.text, dy.text, size.text
            ),
        )
    }

    fn uniform(&mut self, field_name: UniformField, index: Option<u32>) -> Val {
        let t = if field_name == UniformField::ZOffset && index.is_some() {
            ty(Kind::I32, 1)
        } else {
            match field_name {
                UniformField::Colours
                | UniformField::Constants
                | UniformField::Matrices
                | UniformField::AlphaRefs
                | UniformField::FogZ
                | UniformField::FogColour
                | UniformField::ZOffset => ty(Kind::I32, 4),
                UniformField::CoordSizes | UniformField::MapSizes | UniformField::FogParams => {
                    ty(Kind::F32, 4)
                }
            }
        };
        let name = match field_name {
            UniformField::Colours => "colours",
            UniformField::Constants => "constants",
            UniformField::Matrices => "matrices",
            UniformField::CoordSizes => "coord_sizes",
            UniformField::MapSizes => "map_sizes",
            UniformField::AlphaRefs => "alpha_refs",
            UniformField::FogParams => "fog_params",
            UniformField::FogZ => "fog_z",
            UniformField::FogColour => "fog_colour",
            UniformField::ZOffset => "z_offset",
        };
        let text = if let Some(at) = index {
            format!("u.{name}[{at}]")
        } else {
            format!("u.{name}")
        };
        Val::text(t, text)
    }

    fn input_raster(&mut self, index: u8) -> Val {
        Val::text(ty(Kind::F32, 4), format!("in.raster{index}"))
    }

    fn input_stq(&mut self, index: u8) -> Val {
        Val::text(ty(Kind::F32, 3), format!("in.stq{index}"))
    }

    fn input_position_z(&mut self) -> Val {
        Val::text(ty(Kind::F32, 1), "in.position.z".into())
    }

    fn input_sample_depth(&mut self) -> Val {
        Val::text(ty(Kind::F32, 1), "in.sample_depth".into())
    }

    fn let_value(&mut self, name: &str, value: Val) -> Val {
        let keyword = if self.dialect == TextDialect::Wgsl {
            "let"
        } else {
            "auto"
        };
        self.line(&format!("{keyword} {name} = {};", value.text));
        Val::text(value.ty, name.to_owned())
    }

    fn declare_var(&mut self, name: &str, t: Ty, init: Option<Val>) -> Var {
        if self.dialect == TextDialect::Wgsl {
            if let Some(value) = init {
                self.line(&format!("var {name} = {};", value.text));
            } else {
                let type_name = self.type_name(t);
                self.line(&format!("var {name}: {type_name};"));
            }
        } else if let Some(value) = init {
            self.line(&format!("auto {name} = {};", value.text));
        } else {
            let type_name = self.type_name(t);
            self.line(&format!("{type_name} {name};"));
        }
        Var::text(t, name.to_owned())
    }

    fn load_var(&mut self, v: &Var) -> Val {
        Val::text(v.ty, v.text.clone())
    }

    fn assign_var(&mut self, v: &Var, value: Val) {
        self.line(&format!("{} = {};", v.text, value.text));
    }

    fn add_assign(&mut self, v: &Var, value: Val) {
        if self.dialect == TextDialect::Msl {
            self.line(&format!("{} = iadd({}, {});", v.text, v.text, value.text));
        } else {
            self.line(&format!("{} += {};", v.text, value.text));
        }
    }

    fn set_component(&mut self, v: &Var, letter: char, value: Val) {
        self.line(&format!("{}.{letter} = {};", v.text, value.text));
    }

    fn comment(&mut self, text: &str) {
        self.line(&format!("// {text}"));
    }

    fn block_start(&mut self) {
        self.line("{");
        self.indent += 4;
    }

    fn block_end(&mut self) {
        self.indent -= 4;
        self.line("}");
    }

    fn if_start(&mut self, condition: Val) {
        self.line(&format!("if ({}) {{", condition.text));
        self.indent += 4;
    }

    fn else_if_start(&mut self) {
        self.indent -= 4;
    }

    fn else_if_cond(&mut self, condition: Val) {
        self.line(&format!("}} else if ({}) {{", condition.text));
        self.indent += 4;
    }

    fn else_start(&mut self) {
        self.indent -= 4;
        self.line("} else {");
        self.indent += 4;
    }

    fn end_if(&mut self) {
        self.indent -= 4;
        self.line("}");
    }

    fn discard_always(&mut self) {
        if self.dialect == TextDialect::Wgsl {
            self.line("if (true) { discard; }");
        } else {
            self.line("if (true) { discard_fragment(); }");
        }
    }

    fn discard(&mut self) {
        if self.dialect == TextDialect::Wgsl {
            self.line("discard;");
        } else {
            self.line("discard_fragment();");
        }
    }

    fn return_outputs(&mut self, colour: Val, depth: Option<Val>) {
        if self.dual_source {
            self.line(&format!("out_dual.colour = {};", colour.text));
            if let Some(d) = depth {
                self.line(&format!("out_dual.depth = {};", d.text));
            }
            self.line("return out_dual;");
            return;
        }
        if let Some(d) = depth {
            if self.dialect == TextDialect::Wgsl {
                self.line(&format!("return FragmentOut({}, {});", colour.text, d.text));
            } else {
                self.line("FragmentOut result_out;");
                self.line(&format!("result_out.colour = {};", colour.text));
                self.line(&format!("result_out.depth = {};", d.text));
                self.line("return result_out;");
            }
        } else if self.ordered_fetch {
            self.line(&format!("return FragmentOut{{{}}};", colour.text));
        } else {
            self.line(&format!("return {};", colour.text));
        }
    }

    fn logic_op(&self) -> u8 {
        self.logic_op
    }

    fn dual_source(&self) -> bool {
        self.dual_source
    }

    fn declare_dual(&mut self) {
        self.line("FragmentOut out_dual;");
    }

    fn store_secondary(&mut self, value: Val) {
        self.line(&format!("out_dual.secondary = {};", value.text));
    }

    fn logic_previous(&mut self) -> Val {
        Val::text(ty(Kind::F32, 4), "destination".into())
    }

    fn logic_xor(&mut self, a: Val, b: Val) -> Val {
        Val::text(a.ty, format!("({} ^ {})", a.text, b.text))
    }

    fn abs(&mut self, x: Val) -> Val {
        Val::text(x.ty, format!("abs({})", x.text))
    }

    fn utility_pow(&mut self, x: Val, exponent: Val) -> Val {
        Val::text(x.ty, format!("pow({}, {})", x.text, exponent.text))
    }

    fn utility_load(&mut self, binding: u8, at: Val, sample: Option<Val>) -> Val {
        let t = ty(Kind::F32, 4);
        if self.dialect == TextDialect::Wgsl {
            let index = sample.unwrap_or_else(|| Val::text(ty(Kind::I32, 1), "0".into()));
            return Val::text(
                t,
                format!(
                    "textureLoad(image{binding}, vec2<i32>({}), i32({}))",
                    at.text, index.text
                ),
            );
        }
        let extra = match sample {
            Some(i) => format!(", {}", i.text),
            None => String::new(),
        };
        Val::text(t, format!("image{binding}.read(uint2({}){extra})", at.text))
    }

    fn utility_sample(&mut self, binding: u8, uv: Val, explicit: bool) -> Val {
        let t = ty(Kind::F32, 4);
        let text = if self.dialect == TextDialect::Wgsl {
            if explicit {
                format!(
                    "textureSampleLevel(image{binding}, image_sampler, {}, 0.0)",
                    uv.text
                )
            } else {
                format!("textureSample(image{binding}, image_sampler, {})", uv.text)
            }
        } else if explicit {
            format!(
                "image{binding}.sample(image_sampler, {}, level(0.0))",
                uv.text
            )
        } else {
            format!("image{binding}.sample(image_sampler, {})", uv.text)
        };
        Val::text(t, text)
    }

    fn utility_gather(&mut self, binding: u8, uv: Val, channel: u8) -> Val {
        let text = if self.dialect == TextDialect::Wgsl {
            format!(
                "textureGather({channel}, image{binding}, image_sampler, {})",
                uv.text
            )
        } else {
            format!(
                "image{binding}.gather(image_sampler, {}, int2(0), component::{})",
                uv.text,
                ["x", "y", "z", "w"][usize::from(channel)]
            )
        };
        Val::text(ty(Kind::F32, 4), text)
    }

    fn present_height(&mut self) -> Val {
        let t = ty(Kind::U32, 1);
        let text = if self.dialect == TextDialect::Wgsl {
            "textureDimensions(image0).y".into()
        } else {
            "image0.get_height()".into()
        };
        Val::text(t, text)
    }

    fn utility_dimensions(&mut self, binding: u8, _msaa: bool) -> Val {
        let t = ty(Kind::U32, 2);
        let text = if self.dialect == TextDialect::Wgsl {
            format!("textureDimensions(image{binding})")
        } else {
            format!("uint2(image{binding}.get_width(), image{binding}.get_height())")
        };
        Val::text(t, text)
    }

    fn utility_samples(&mut self) -> Val {
        let t = ty(Kind::U32, 1);
        let text = if self.dialect == TextDialect::Wgsl {
            "textureNumSamples(image0)".into()
        } else {
            "image0.get_num_samples()".into()
        };
        Val::text(t, text)
    }

    fn copy_depth(&mut self, at: Val) -> Val {
        let value_text = if self.dialect == TextDialect::Wgsl {
            format!("textureLoad(image1, vec2<i32>({}), 0)", at.text)
        } else {
            format!("image1.read({})", at.text)
        };
        let value = Val::text(ty(Kind::F32, 1), value_text);
        let fifteen = self.f32_const(16777215.0);
        let scaled = self.mul(value, fifteen);
        let rounded = self.round(scaled);
        let converted = self.float_to_u32(rounded);
        let z = self.let_value("z", converted);
        let mask = self.u32_const(255);
        let sixteen = self.u32_const(16);
        let r = self.shr(z.clone(), sixteen);
        let eight = self.u32_const(8);
        let g_inner = self.shr(z.clone(), eight);
        let g_paren = self.paren(g_inner);
        let g = self.bit_and(g_paren, mask.clone());
        let b = self.bit_and(z, mask.clone());
        self.vec_make(ty(Kind::U32, 4), &[r, g, b, mask])
    }

    fn copy_signed_min(&mut self, x: Val, y: Val) -> Val {
        let t = ty(Kind::U32, 1);
        let text = if self.dialect == TextDialect::Wgsl {
            format!("u32(min(i32({}), i32({})))", x.text, y.text)
        } else {
            format!("uint(min(int({}), int({})))", x.text, y.text)
        };
        Val::text(t, text)
    }

    fn utility_constant(&mut self, index: u32, name: &str, default: UtilityDefault) -> Val {
        let t = match default {
            UtilityDefault::Bool(_) => ty(Kind::Boolean, 1),
            UtilityDefault::U32(_) => ty(Kind::U32, 1),
        };
        let fallback = match default {
            UtilityDefault::Bool(value) => self.bool_const(value),
            UtilityDefault::U32(value) => self.u32_const(value),
        };
        if self.dialect == TextDialect::Wgsl {
            let type_name = self.type_name(t);
            self.line(&format!(
                "override {name}: {type_name} = {};",
                fallback.text
            ));
            return Val::text(t, name.to_owned());
        }
        let type_name = self.type_name(t);
        self.line(&format!(
            "constant {type_name} {name} [[function_constant({index})]];"
        ));
        Val::text(
            t,
            format!(
                "(is_function_constant_defined({name}) ? {name} : {})",
                fallback.text
            ),
        )
    }

    fn gamma_bitcast(&mut self, bits: Val) -> Val {
        self.bitcast(ty(Kind::F32, bits.ty.width), bits)
    }

    fn float_bits(&mut self, value: Val) -> Val {
        self.bitcast(ty(Kind::U32, value.ty.width), value)
    }

    fn utility_vertex_output(&mut self, position: Val, uv: Option<Val>) {
        match uv {
            Some(coord) => {
                if self.dialect == TextDialect::Wgsl {
                    self.line(&format!(
                        "return Vertex({}, {});",
                        position.text, coord.text
                    ));
                } else {
                    self.line(&format!("return {{{}, {}}};", position.text, coord.text));
                }
            }
            None => self.line(&format!("return {};", position.text)),
        }
    }

    fn loop_begin(&mut self, _counter: &Var, name: &str, limit: Val) -> LoopToken {
        self.line(&format!("while ({name} < {}) {{", limit.text));
        self.indent += 4;
        LoopToken::default()
    }

    fn loop_increment_begin(&mut self, _token: &LoopToken) {}

    fn loop_increment_end(&mut self, _token: &LoopToken) {
        self.indent -= 4;
        self.line("}");
    }
}

fn packed_value_shared<E: Emit + ?Sized>(em: &mut E, value: Val, shift: u8) -> Val {
    match shift {
        0 => em.component(value, 'r'),
        1 => {
            let g = em.component(value.clone(), 'g');
            let eight = em.u32_const(8);
            let shifted = em.shl(g, eight);
            let left = em.paren(shifted);
            let r = em.component(value, 'r');
            let parts = [left, r];
            let joined = em.bit_or_list(&parts);
            em.paren(joined)
        }
        _ => {
            let b = em.component(value.clone(), 'b');
            let sixteen = em.u32_const(16);
            let shifted_b = em.shl(b, sixteen);
            let left = em.paren(shifted_b);
            let g = em.component(value.clone(), 'g');
            let eight = em.u32_const(8);
            let shifted_g = em.shl(g, eight);
            let middle = em.paren(shifted_g);
            let right = em.component(value, 'r');
            let parts = [left, middle, right];
            let joined = em.bit_or_list(&parts);
            em.paren(joined)
        }
    }
}

fn lane_scalar<E: Emit + ?Sized>(em: &mut E, alpha: bool, value: i32) -> Val {
    if alpha {
        em.i32_const(value)
    } else {
        let c = em.i32_const(value);
        em.vec_splat(Kind::I32, 3, c)
    }
}

fn lane_shift<E: Emit + ?Sized>(em: &mut E, alpha: bool, value: u8) -> Val {
    if alpha {
        em.u32_const(u32::from(value))
    } else {
        let c = em.u32_const(u32::from(value));
        em.vec_splat(Kind::U32, 3, c)
    }
}

fn emit_operation<E: Emit + ?Sized>(
    em: &mut E,
    word: u32,
    alpha: bool,
    args: &[Val; 4],
    colour_args: &[Val; 4],
) -> Val {
    let name = if alpha { "alpha" } else { "colour" };
    let bias = field(word, 16, 3);
    let sub = field(word, 18, 1) != 0;
    let shift = field(word, 20, 3);
    let clamped = field(word, 19, 1) != 0;
    let lo: i32 = if clamped { 0 } else { -1024 };
    let hi: i32 = if clamped { 255 } else { 1023 };
    let a = args[0].clone();
    let b = args[1].clone();
    let c = args[2].clone();
    let d = args[3].clone();
    let result: Val;
    if bias == 3 {
        let selected = if shift == 3 {
            if sub {
                em.cmp("==", a, b)
            } else {
                em.cmp(">", a, b)
            }
        } else {
            let packed_a = packed_value_shared(em, colour_args[0].clone(), shift);
            let packed_b = packed_value_shared(em, colour_args[1].clone(), shift);
            if sub {
                em.cmp("==", packed_a, packed_b)
            } else {
                em.cmp(">", packed_a, packed_b)
            }
        };
        let zero = lane_scalar(em, alpha, 0);
        let picked = em.select(zero, c, selected);
        result = em.add(d, picked);
    } else {
        let blend_name = format!("{name}_blend");
        let shift_c = lane_shift(em, alpha, 7);
        let c_shifted = em.shr(c.clone(), shift_c);
        let shift_paren = em.paren(c_shifted);
        let added = em.add(c, shift_paren);
        let blend = em.let_value(&blend_name, added);
        let mix_name = format!("{name}_mix");
        let two_fifty_six = lane_scalar(em, alpha, 256);
        let diff = em.sub(two_fifty_six, blend.clone());
        let diff_paren = em.paren(diff);
        let left = em.mul(a, diff_paren);
        let right = em.mul(b, blend);
        let mixed_sum = em.add(left, right);
        let mix = em.let_value(&mix_name, mixed_sum);
        let bias_value = lane_scalar(em, alpha, [0, 128, -128][usize::from(bias)]);
        let eight = lane_shift(em, alpha, 8);
        if shift == 3 {
            let shifted_mix = em.shr(mix, eight);
            let shift_term = em.paren(shifted_mix);
            let sum = if sub {
                let d_bias = em.add(d, bias_value);
                em.sub(d_bias, shift_term)
            } else {
                let d_bias = em.add(d, bias_value);
                em.add(d_bias, shift_term)
            };
            let sum_paren = em.paren(sum);
            let shift_one = lane_shift(em, alpha, 1);
            result = em.shr(sum_paren, shift_one);
        } else {
            let amount = lane_shift(em, alpha, shift);
            let round_value = if sub { 127 } else { 128 };
            let round = lane_scalar(em, alpha, round_value);
            let d_bias = em.add(d, bias_value);
            let left_inner = em.paren(d_bias);
            let left_inner_shift = em.shl(left_inner, amount.clone());
            let left = em.paren(left_inner_shift);
            let mix_shift_inner = em.shl(mix, amount);
            let mix_shift = em.paren(mix_shift_inner);
            let right_sum_inner = em.add(mix_shift, round);
            let right_sum = em.paren(right_sum_inner);
            let right_inner = em.shr(right_sum, eight);
            let right = em.paren(right_inner);
            result = if sub {
                em.sub(left, right)
            } else {
                em.add(left, right)
            };
        }
    }
    let result_name = format!("{name}_result");
    let lo_val = lane_scalar(em, alpha, lo);
    let hi_val = lane_scalar(em, alpha, hi);
    let clamped_val = em.clamp(result, lo_val, hi_val);
    em.let_value(&result_name, clamped_val)
}

fn wrap_axis_shared<E: Emit + ?Sized>(em: &mut E, base: &Val, axis: char, mode: u8) -> Val {
    match mode {
        0 => em.component(base.clone(), axis),
        6 => em.i32_const(0),
        _ => {
            let mask = ((32768u32 >> (mode - 1)) - 1) as i32;
            let component = em.component(base.clone(), axis);
            {
                let mask_val = em.i32_const(mask);
                em.bit_and(component, mask_val)
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Enhancements {
    anisotropy: u8,
    anisotropic_maps: u8,
    direct_maps: u8,
    lod_free_maps: u8,
}

struct FragContext {
    enhancements: Enhancements,
    dx: [Val; 8],
    dy: [Val; 8],
    st: [Val; 8],
    indirect: [Val; 4],
    raster: [Val; 2],
    raster_set: [bool; 2],
    regs: [Var; 4],
    coord_vars: [Var; 16],
    z_texel: Option<Var>,
    fragment_z: Option<Val>,
    z: Option<Val>,
    fogged: Option<Val>,
    pixel: Option<Var>,
}

impl FragContext {
    fn new(enhancements: Enhancements) -> Self {
        Self {
            enhancements,
            dx: std::array::from_fn(|_| Val::default()),
            dy: std::array::from_fn(|_| Val::default()),
            st: std::array::from_fn(|_| Val::default()),
            indirect: std::array::from_fn(|_| Val::default()),
            raster: std::array::from_fn(|_| Val::default()),
            raster_set: [false, false],
            regs: std::array::from_fn(|_| Var::default()),
            coord_vars: std::array::from_fn(|_| Var::default()),
            z_texel: None,
            fragment_z: None,
            z: None,
            fogged: None,
            pixel: None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn write_sample_shared<E: Emit + ?Sized>(
    em: &mut E,
    map: u8,
    source: Option<u8>,
    coord: Val,
    shifts: [u8; 2],
    anisotropy: u8,
    replacement: bool,
    lod_free: bool,
    ctx: &FragContext,
) -> Val {
    let coord_f = em.cast_to_f32(coord);
    let one_twenty_eight = em.f32_const(128.0);
    let divided = em.div(coord_f, one_twenty_eight);
    let scaled = em.paren(divided);
    let map_size = em.uniform(UniformField::MapSizes, Some(u32::from(map)));
    let inverse_size = em.swizzle(map_size, "zw");
    let position = em.mul(scaled, inverse_size.clone());
    let word = 1 + u32::from(map) / 4;
    let left = 24 - (u32::from(map) % 4) * 8;
    let z_word = em.uniform(UniformField::ZOffset, Some(word));
    let left_shift = em.u32_const(left);
    let bias_shift = em.shl(z_word, left_shift);
    let bias_shift_paren = em.paren(bias_shift);
    let twenty_four = em.u32_const(24);
    let bias_inner = em.shr(bias_shift_paren, twenty_four);
    let divisor_s = em.f32_from_int(1u32 << shifts[0]);
    let divisor_t = em.f32_from_int(1u32 << shifts[1]);
    let divisor = em.vec_make(ty(Kind::F32, 2), &[divisor_s, divisor_t]);
    let fog_params = em.uniform(UniformField::FogParams, None);
    let scale = em.component(fog_params, 'z');
    let zero_scalar = em.f32_const(0.0);
    let zero = em.vec_splat(Kind::F32, 2, zero_scalar);
    let dx = match source {
        Some(index) => ctx.dx[usize::from(index)].clone(),
        None => zero.clone(),
    };
    let dy = match source {
        Some(index) => ctx.dy[usize::from(index)].clone(),
        None => zero.clone(),
    };
    let texel = if anisotropy > 1 && (source.is_some() || replacement) {
        let bias_ratio = em.cast_to_f32(bias_inner.clone());
        let sixteen = em.f32_const(16.0);
        let bias_fraction = em.div(bias_ratio, sixteen);
        let bias = em.exp2(bias_fraction);
        let gx = if source.is_none() {
            zero.clone()
        } else {
            let dx_inv = em.mul(dx, inverse_size.clone());
            let dx_scale = em.mul(dx_inv, scale.clone());
            let dx_bias = em.mul(dx_scale, bias.clone());
            em.div(dx_bias, divisor.clone())
        };
        let gy = if source.is_none() {
            zero
        } else {
            let dy_inv = em.mul(dy, inverse_size);
            let dy_scale = em.mul(dy_inv, scale);
            let dy_bias = em.mul(dy_scale, bias);
            em.div(dy_bias, divisor.clone())
        };
        if replacement {
            em.sample_direct(map, position, gx, gy)
        } else {
            let size = em.texture_size(map, false, false);
            em.anisotropic(map, position, gx, gy, anisotropy, size)
        }
    } else if lod_free && !replacement {
        em.sample_level(map, false, position)
    } else {
        let coord_sizes = em.uniform(UniformField::CoordSizes, Some(u32::from(map)));
        let mode_f = em.component(coord_sizes, 'z');
        let mode = em.float_to_u32(mode_f);
        let lod = if lod_free {
            em.i32_const(0)
        } else {
            em.lod16(dx, dy, divisor, scale, bias_inner, mode.clone())
        };
        if replacement {
            em.sample_direct(map, position, lod, mode)
        } else {
            em.quantized_sample(map, position, lod, mode)
        }
    };
    let full = em.f32_const(255.0);
    let scaled_texel = em.mul(texel, full);
    let rounded = em.round(scaled_texel);
    // Every sampled format is normalized (or depth in [0, 1]), and a mip blend or
    // anisotropic average of samples stays in that range.
    em.bounded_to_i32(rounded)
}

fn alpha_input_shared<E: Emit + ?Sized>(
    em: &mut E,
    select_: u8,
    ctx: &FragContext,
    texture: &Val,
    raster: &Option<Val>,
    konst_alpha: &Option<Val>,
) -> Val {
    match select_ {
        0..=3 => {
            let reg = em.load_var(&ctx.regs[usize::from(select_)]);
            em.component(reg, 'a')
        }
        4 => em.component(texture.clone(), 'a'),
        5 => {
            let r = raster.clone().expect("raster input");
            em.component(r, 'a')
        }
        6 => konst_alpha.clone().expect("constant alpha"),
        _ => em.i32_const(0),
    }
}

fn colour_input_shared<E: Emit + ?Sized>(
    em: &mut E,
    select_: u8,
    ctx: &FragContext,
    texture: &Val,
    raster: &Option<Val>,
    konst_colour: &Option<Val>,
) -> Val {
    match select_ {
        0..=7 => {
            let reg = em.load_var(&ctx.regs[usize::from(select_ / 2)]);
            if select_.is_multiple_of(2) {
                em.swizzle(reg, "rgb")
            } else {
                let alpha = em.component(reg, 'a');
                em.copy_vec(ty(Kind::I32, 3), alpha)
            }
        }
        8 => em.swizzle(texture.clone(), "rgb"),
        9 => {
            let alpha = em.component(texture.clone(), 'a');
            em.copy_vec(ty(Kind::I32, 3), alpha)
        }
        10 => {
            let r = raster.clone().expect("raster input");
            em.swizzle(r, "rgb")
        }
        11 => {
            let r = raster.clone().expect("raster input");
            let alpha = em.component(r, 'a');
            em.copy_vec(ty(Kind::I32, 3), alpha)
        }
        12 => {
            let c = em.i32_const(255);
            em.vec_splat(Kind::I32, 3, c)
        }
        13 => {
            let c = em.i32_const(128);
            em.vec_splat(Kind::I32, 3, c)
        }
        14 => konst_colour.clone().expect("constant colour"),
        _ => {
            let c = em.i32_const(0);
            em.vec_splat(Kind::I32, 3, c)
        }
    }
}

fn sample_stage_shared<E: Emit + ?Sized>(
    em: &mut E,
    ctx: &FragContext,
    index: usize,
    stage: &Stage,
    anisotropy: u8,
    replacement: bool,
) -> Val {
    let Some(map) = stage.texture else {
        let c = em.i32_const(255);
        return em.vec_splat(Kind::I32, 4, c);
    };
    let coord = em.load_var(&ctx.coord_vars[index]);
    let source = stage.coord.as_ref().and_then(|coord| coord.source);
    let anisotropic = ctx.enhancements.anisotropic_maps & (1 << map) != 0;
    write_sample_shared(
        em,
        map,
        source,
        coord,
        [0, 0],
        if anisotropic { anisotropy } else { 1 },
        replacement,
        ctx.enhancements.lod_free_maps & (1 << map) != 0,
        ctx,
    )
}

fn emit_coordinate_shared<E: Emit + ?Sized>(
    em: &mut E,
    ctx: &mut FragContext,
    index: usize,
    coord: &Coordinate,
) {
    let base_expr = match coord.source {
        None => {
            let c = em.i32_const(0);
            em.vec_splat(Kind::I32, 2, c)
        }
        Some(source) => ctx.st[usize::from(source)].clone(),
    };
    let base_coord = em.let_value("base_coord", base_expr);
    let wraps = [
        wrap_axis_shared(em, &base_coord, 'x', coord.wrap[0]),
        wrap_axis_shared(em, &base_coord, 'y', coord.wrap[1]),
    ];
    let coord_init = em.vec_make(ty(Kind::I32, 2), &wraps);
    let coord_var = em.declare_var("coord", ty(Kind::I32, 2), Some(coord_init));
    if let Some(offset) = &coord.offset {
        let indirect_val = match offset.sample {
            None => {
                let c = em.i32_const(0);
                em.vec_splat(Kind::I32, 3, c)
            }
            Some(slot) => ctx.indirect[usize::from(slot)].clone(),
        };
        let mask: u32 = [255, 31, 15, 7][usize::from(offset.format)];
        let bias: i32 = if offset.format == 0 { -128 } else { 1 };
        let mut adds = [0i32; 3];
        for (add, flag) in adds.iter_mut().zip([1u8, 2, 4]) {
            *add = if offset.bias & flag == 0 { 0 } else { bias };
        }
        let add_parts = [
            em.i32_const(adds[0]),
            em.i32_const(adds[1]),
            em.i32_const(adds[2]),
        ];
        let mask_const = em.i32_const(mask as i32);
        let mask_vec = em.vec_splat(Kind::I32, 3, mask_const);
        let masked = em.bit_and(indirect_val, mask_vec);
        let masked_paren = em.paren(masked);
        let add_vec = em.vec_make(ty(Kind::I32, 3), &add_parts);
        let ind_expr = em.add(masked_paren, add_vec);
        let ind = em.let_value("ind", ind_expr);
        let first = 2 * u32::from(offset.matrix);
        let matrix_s = em.uniform(UniformField::Matrices, Some(first));
        let matrix_s = em.let_value("matrix_s", matrix_s);
        let delta = if offset.kind == 0 {
            let matrix_t = em.uniform(UniformField::Matrices, Some(first + 1));
            let matrix_t = em.let_value("matrix_t", matrix_t);
            let s_xyz = em.swizzle(matrix_s.clone(), "xyz");
            let dot_s = em.dot(s_xyz, ind.clone());
            let t_xyz = em.swizzle(matrix_t, "xyz");
            let dot_t = em.dot(t_xyz, ind);
            let dots = [dot_s, dot_t];
            let delta_vec = em.vec_make(ty(Kind::I32, 2), &dots);
            let three = em.u32_const(3);
            let three_vec = em.vec_splat(Kind::U32, 2, three);
            let shifted = em.shr(delta_vec, three_vec);
            em.let_value("delta", shifted)
        } else {
            let component_index = u32::from(offset.kind - 1);
            let scaled_component = em.component_at(ind, component_index);
            let scaled = em.scale_vec(base_coord.clone(), scaled_component);
            let scaled_paren = em.paren(scaled);
            let eight = em.u32_const(8);
            let eight_vec = em.vec_splat(Kind::U32, 2, eight);
            let shifted = em.shr(scaled_paren, eight_vec);
            em.let_value("delta", shifted)
        };
        let matrix_s_w = em.component(matrix_s, 'w');
        let exponent = em.let_value("exponent", matrix_s_w);
        let zero = em.i32_const(0);
        let negative_cond = em.cmp("<", exponent.clone(), zero);
        em.if_start(negative_cond);
        let neg_exponent = em.negated_as_u32(exponent.clone());
        let negative_amount = em.vec_splat(Kind::U32, 2, neg_exponent);
        let negative_shift = em.shr(delta.clone(), negative_amount);
        em.add_assign(&coord_var, negative_shift);
        em.else_if_start();
        let twenty_four = em.i32_const(24);
        let positive_cond = em.cmp("<", exponent.clone(), twenty_four);
        em.else_if_cond(positive_cond);
        let positive_amount_scalar = em.cast_s32_to_u32(exponent);
        let positive_amount = em.vec_splat(Kind::U32, 2, positive_amount_scalar);
        let positive_shift = em.shl(delta, positive_amount);
        em.add_assign(&coord_var, positive_shift);
        em.end_if();
    }
    if coord.add_previous {
        let previous = em.load_var(&ctx.coord_vars[index - 1]);
        em.add_assign(&coord_var, previous);
    }
    if coord.offset.is_some() || coord.add_previous {
        let loaded = em.load_var(&coord_var);
        let masked = em.coord24(loaded);
        em.assign_var(&ctx.coord_vars[index], masked);
    } else {
        let loaded = em.load_var(&coord_var);
        em.assign_var(&ctx.coord_vars[index], loaded);
    }
}

fn emit_stage_shared<E: Emit + ?Sized>(
    em: &mut E,
    ctx: &mut FragContext,
    index: usize,
    stage: &Stage,
    capture_z: bool,
) {
    if stage.coord.is_some() {
        let coord_name = format!("coord{index}");
        ctx.coord_vars[index] = em.declare_var(&coord_name, ty(Kind::I32, 2), None);
    }
    let stage_comment = format!("TEV stage {index}");
    em.comment(&stage_comment);
    em.block_start();
    if let Some(coord) = &stage.coord {
        let coord = coord.clone();
        emit_coordinate_shared(em, ctx, index, &coord);
    }
    let textured = stage.texture_swap.is_some() && stage.texture.is_some();
    let map = stage.texture.unwrap_or(0);
    let use_anisotropy = textured && ctx.enhancements.anisotropic_maps & (1 << map) != 0;
    let replacement = textured && ctx.enhancements.direct_maps & (1 << map) != 0;
    let anisotropy = if use_anisotropy {
        ctx.enhancements.anisotropy
    } else {
        1
    };
    let sample = sample_stage_shared(em, ctx, index, stage, anisotropy, replacement);
    let texel = em.let_value("texel", sample);
    if capture_z {
        if use_anisotropy || replacement {
            let z_sample = sample_stage_shared(em, ctx, index, stage, 1, false);
            let z_texel = ctx.z_texel.clone().expect("z texture");
            em.assign_var(&z_texel, z_sample);
        } else {
            let z_texel = ctx.z_texel.clone().expect("z texture");
            em.assign_var(&z_texel, texel.clone());
        }
    }
    let texture = match stage.texture_swap {
        None => em.let_value("texture", texel),
        Some(swap) => {
            let swizzled = em.swizzle_packed(texel, swap);
            em.let_value("texture", swizzled)
        }
    };
    let mut raster_input: Option<Val> = None;
    if let Some((channel, raster_swap)) = stage.raster {
        let mut bump_val: Option<Val> = None;
        if channel == 5 || channel == 6 {
            let bump_expr = match stage.bump {
                None => em.i32_const(0),
                Some((slot, mask, component)) => {
                    let indirect = ctx.indirect[usize::from(slot)].clone();
                    let extracted = em.component_at(indirect, u32::from(component - 1));
                    let mask_val = em.i32_const(i32::from(mask));
                    em.bit_and(extracted, mask_val)
                }
            };
            bump_val = Some(em.let_value("bump", bump_expr));
        }
        let raster_expr = match channel {
            0 | 1 => {
                let raster = ctx.raster[usize::from(channel)].clone();
                em.swizzle_packed(raster, raster_swap)
            }
            5 => {
                let bump = bump_val.clone().expect("bump sample");
                em.vec_splat(Kind::I32, 4, bump)
            }
            6 => {
                let bump = bump_val.clone().expect("bump sample");
                let five = em.u32_const(5);
                let shifted = em.shr(bump.clone(), five);
                let paren = em.paren(shifted);
                let combined = em.bit_or(bump, paren);
                em.vec_splat(Kind::I32, 4, combined)
            }
            _ => {
                let c = em.i32_const(0);
                em.vec_splat(Kind::I32, 4, c)
            }
        };
        raster_input = Some(em.let_value("raster", raster_expr));
    }
    let mut konst_colour_val: Option<Val> = None;
    if let Some(konst) = stage.konst_colour {
        let value = em.konst_value(konst, true);
        konst_colour_val = Some(em.let_value("konst_colour", value));
    }
    let mut konst_alpha_val: Option<Val> = None;
    if let Some(konst) = stage.konst_alpha {
        let value = em.konst_value(konst, false);
        konst_alpha_val = Some(em.let_value("konst_alpha", value));
    }
    let colour_selectors = selectors(stage.colour, false);
    let alpha_selectors = selectors(stage.alpha, true);
    let mut colour_args: [Val; 4] = std::array::from_fn(|_| Val::default());
    let mut alpha_args: [Val; 4] = std::array::from_fn(|_| Val::default());
    let arg_names = ['a', 'b', 'c', 'd'];
    for which in 0..4 {
        let colour_name = format!("colour_{}", arg_names[which]);
        let mut colour_expr = colour_input_shared(
            em,
            colour_selectors[which],
            ctx,
            &texture,
            &raster_input,
            &konst_colour_val,
        );
        if which < 3 {
            let mask = em.i32_const(255);
            let mask_vec = em.vec_splat(Kind::I32, 3, mask);
            colour_expr = em.bit_and(colour_expr, mask_vec);
        }
        colour_args[which] = em.let_value(&colour_name, colour_expr);
        let alpha_name = format!("alpha_{}", arg_names[which]);
        let mut alpha_expr = alpha_input_shared(
            em,
            alpha_selectors[which],
            ctx,
            &texture,
            &raster_input,
            &konst_alpha_val,
        );
        if which < 3 {
            let mask = em.i32_const(255);
            alpha_expr = em.bit_and(alpha_expr, mask);
        }
        alpha_args[which] = em.let_value(&alpha_name, alpha_expr);
    }
    let colour_result = emit_operation(em, stage.colour, false, &colour_args, &colour_args);
    let alpha_result = emit_operation(em, stage.alpha, true, &alpha_args, &colour_args);
    let colour_out = field(stage.colour, 22, 3);
    let alpha_out = field(stage.alpha, 22, 3);
    let colour_reg = em.load_var(&ctx.regs[usize::from(colour_out)]);
    let colour_alpha = em.component(colour_reg, 'a');
    let colour_parts = [colour_result, colour_alpha];
    let new_colour = em.vec_make(ty(Kind::I32, 4), &colour_parts);
    let colour_var = ctx.regs[usize::from(colour_out)].clone();
    em.assign_var(&colour_var, new_colour);
    let alpha_reg = em.load_var(&ctx.regs[usize::from(alpha_out)]);
    let alpha_rgb = em.swizzle(alpha_reg, "rgb");
    let alpha_parts = [alpha_rgb, alpha_result];
    let new_alpha = em.vec_make(ty(Kind::I32, 4), &alpha_parts);
    let alpha_var = ctx.regs[usize::from(alpha_out)].clone();
    em.assign_var(&alpha_var, new_alpha);
    em.block_end();
}

fn alpha_test_shared<E: Emit + ?Sized>(em: &mut E, key: &Key, result: Val) {
    let AlphaTest::Compare(first, second, logic) = key.alpha else {
        return;
    };
    let operators = ["", "<", "==", "<=", ">", "!=", ">="];
    let mut comparisons = [Val::default(), Val::default()];
    for (which, op) in [first, second].into_iter().enumerate() {
        comparisons[which] = match op {
            0 => em.bool_const(false),
            7 => em.bool_const(true),
            _ => {
                let component = em.component(result.clone(), 'a');
                let refs = em.uniform(UniformField::AlphaRefs, None);
                let reference = em.component_at(refs, which as u32);
                em.cmp(operators[usize::from(op)], component, reference)
            }
        };
    }
    let logic_str = ["&&", "||", "!=", "=="][usize::from(logic)];
    let first_paren = em.paren(comparisons[0].clone());
    let second_paren = em.paren(comparisons[1].clone());
    let combined = em.logical(logic_str, first_paren, second_paren);
    let inverted = em.logical_not(combined);
    em.if_start(inverted);
    em.discard();
    em.end_if();
}

fn fog_block_shared<E: Emit + ?Sized>(em: &mut E, key: &Key, result: Val, z: Val) -> Val {
    let (fog_kind, fog_ortho) = key.fog.expect("fog kind");
    let fog_params = em.uniform(UniformField::FogParams, None);
    let fog_a_component = em.component(fog_params.clone(), 'x');
    let fog_a_zero = em.zero_nan(fog_a_component);
    let fog_a = em.let_value("fog_a", fog_a_zero);
    let fog_c_component = em.component(fog_params, 'y');
    let fog_c_zero = em.zero_nan(fog_c_component);
    let fog_c = em.let_value("fog_c", fog_c_zero);
    let fog_eye = if fog_ortho {
        let z_float = em.cast_to_f32(z);
        let scaled = em.mul(fog_a, z_float);
        let divisor = em.f32_const(16777215.0);
        let eye = em.div(scaled, divisor);
        em.let_value("eye_z", eye)
    } else {
        let fog_z = em.uniform(UniformField::FogZ, None);
        let fog_z_x = em.component(fog_z.clone(), 'x');
        let fog_z_y = em.component(fog_z, 'y');
        let shift_amount = em.cast_s32_to_u32(fog_z_y);
        let shifted = em.shr(z, shift_amount);
        let shifted_paren = em.paren(shifted);
        let denominator_expr = em.sub(fog_z_x, shifted_paren);
        let denominator = em.let_value("denominator", denominator_expr);
        let one = em.f32_const(1.0);
        let eye_z = em.declare_var("eye_z", ty(Kind::F32, 1), Some(one));
        let zero = em.i32_const(0);
        let cond = em.cmp("!=", denominator.clone(), zero);
        em.if_start(cond);
        let fifteen = em.f32_const(16777215.0);
        let numerator = em.mul(fog_a, fifteen);
        let denominator_f = em.cast_to_f32(denominator);
        let eye_value = em.div(numerator, denominator_f);
        em.assign_var(&eye_z, eye_value);
        em.end_if();
        em.load_var(&eye_z)
    };
    let one = em.f32_const(1.0);
    let diff = em.sub(fog_eye, fog_c);
    let zero = em.zero_nan(diff);
    let zero_f = em.f32_const(0.0);
    let one_f = em.f32_const(1.0);
    let f_expr = em.clamp(zero, zero_f, one_f);
    let f = em.let_value("f", f_expr);
    let minus_eight = em.f32_const(-8.0);
    let amount: Val = match fog_kind {
        4 => {
            let product = em.mul(minus_eight, f);
            let exponential = em.exp2(product);
            em.sub(one, exponential)
        }
        5 => {
            let product = em.mul(minus_eight, f.clone());
            let squared_product = em.mul(product, f);
            let exponential = em.exp2(squared_product);
            em.sub(one, exponential)
        }
        6 => {
            let inner = em.sub(one, f);
            let inner_paren = em.paren(inner);
            let product = em.mul(minus_eight, inner_paren);
            em.exp2(product)
        }
        7 => {
            let inner = em.sub(one, f);
            let inner_paren = em.paren(inner);
            let product = em.mul(minus_eight, inner_paren.clone());
            let squared = em.mul(product, inner_paren);
            em.exp2(squared)
        }
        _ => f,
    };
    let amount_zero = em.zero_nan(amount);
    let two_fifty_six_f = em.f32_const(256.0);
    let scaled = em.mul(two_fifty_six_f, amount_zero);
    let floored = em.floor(scaled);
    let converted = em.cast_to_i32(floored);
    let factor = em.let_value("factor", converted);
    let result_rgb = em.swizzle(result, "rgb");
    let two_fifty_six = em.i32_const(256);
    let mask_inner = em.sub(two_fifty_six, factor.clone());
    let mask = em.paren(mask_inner);
    let fog_colour = em.uniform(UniformField::FogColour, None);
    let fog_rgb = em.swizzle(fog_colour, "rgb");
    let blended_left = em.mul(result_rgb, mask);
    let blended_right = em.mul(fog_rgb, factor);
    let blended = em.add(blended_left, blended_right);
    let blended_paren = em.paren(blended);
    let eight = em.u32_const(8);
    let eight_vec = em.vec_splat(Kind::U32, 3, eight);
    let fogged = em.shr(blended_paren, eight_vec);
    em.let_value("fogged", fogged)
}

/// Moves the pixel's 24 bits to the channels of RGBA6 from RGB8, or the other way round.
fn repack<E: Emit + ?Sized>(em: &mut E, ctx: &FragContext, to_rgba6: bool) {
    let pixel = ctx.pixel.clone().expect("pixel");
    let loaded = em.load_var(&pixel);
    // Where the source channels lie in the word, and how many low bits of each it lacks.
    let (places, dropped) = if to_rgba6 {
        (&[('r', 16), ('g', 8), ('b', 0)][..], 0)
    } else {
        (&[('r', 18), ('g', 12), ('b', 6), ('a', 0)][..], 2)
    };
    let mut parts = Vec::new();
    for &(channel, place) in places {
        let mut value = em.component(loaded.clone(), channel);
        for (amount, left) in [(dropped, false), (place, true)] {
            if amount != 0 {
                let amount = em.u32_const(amount);
                let shifted = if left {
                    em.shl(value, amount)
                } else {
                    em.shr(value, amount)
                };
                value = em.paren(shifted);
            }
        }
        parts.push(value);
    }
    let joined = em.bit_or_list(&parts);
    let word = em.let_value("word", joined);
    let (shifts, width) = if to_rgba6 {
        ([18, 12, 6, 0], 63)
    } else {
        ([16, 8, 0, 0], 255)
    };
    let channels = shifts.map(|shift| {
        let shift = em.u32_const(shift);
        let moved = em.shr(word.clone(), shift);
        let moved = em.paren(moved);
        let mask = em.i32_const(width);
        let channel = em.bit_and(moved, mask);
        if to_rgba6 {
            let channel = em.paren(channel);
            let two = em.u32_const(2);
            em.shl(channel, two)
        } else {
            channel
        }
    });
    let packed = em.vec_make(ty(Kind::I32, 4), &channels);
    em.assign_var(&pixel, packed);
}

fn logic_colour<E: Emit + ?Sized>(em: &mut E, op: u8, src: Val) -> Val {
    let previous = em.logic_previous();
    let full = em.f32_const(255.0);
    let scaled = em.mul(previous, full);
    let rounded = em.round(scaled);
    let converted = em.cast_to_i32(rounded);
    let dst = em.let_value("dst_bits", converted);
    let mask_scalar = em.i32_const(255);
    let mask = em.vec_splat(Kind::I32, 4, mask_scalar);
    match op {
        1 => em.bit_and(src, dst),
        2 => {
            let inverted = em.logic_xor(dst, mask);
            em.bit_and(src, inverted)
        }
        4 => {
            let inverted = em.logic_xor(src, mask);
            em.bit_and(inverted, dst)
        }
        6 => em.logic_xor(src, dst),
        7 => em.bit_or(src, dst),
        8 => {
            let combined = em.bit_or(src, dst);
            let combined_paren = em.paren(combined);
            em.logic_xor(combined_paren, mask)
        }
        9 => {
            let xored = em.logic_xor(src, dst);
            em.logic_xor(xored, mask)
        }
        11 => {
            let inverted = em.logic_xor(dst, mask);
            em.bit_or(src, inverted)
        }
        13 => {
            let inverted = em.logic_xor(src, mask);
            em.bit_or(inverted, dst)
        }
        14 => {
            let combined = em.bit_and(src, dst);
            let combined_paren = em.paren(combined);
            em.logic_xor(combined_paren, mask)
        }
        _ => panic!("unexpected binary logic operation"),
    }
}

pub(crate) fn widen_copy<E: Emit + ?Sized>(em: &mut E, v: Val, widths: u32) -> Val {
    let shift_value = 8 - widths;
    let shift = em.u32_const(shift_value);
    let shifted = em.shr(v, shift.clone());
    let n = em.paren(shifted);
    let left = em.shl(n.clone(), shift);
    let left = em.paren(left);
    let right_shift = em.u32_const(2 * widths - 8);
    let right_shifted = em.shr(n, right_shift);
    let right = em.paren(right_shifted);
    let combined = em.bit_or(left, right);
    em.paren(combined)
}

pub(crate) fn emit_fragment_body<E: Emit + ?Sized>(em: &mut E, key: &Key, options: ModuleOptions) {
    let efb = options.efb;
    let used = used_maps_and_coords(key);
    let direct_maps = if options.replacements {
        key.direct_colour_maps()
    } else {
        0
    };
    let enhancements = Enhancements {
        anisotropy: options.anisotropy,
        anisotropic_maps: options.anisotropic_maps,
        direct_maps,
        lod_free_maps: key.lod_free_maps,
    };
    let writes_depth = writes_frag_depth(key, efb);
    let mut ctx = FragContext::new(enhancements);
    if key.alpha == AlphaTest::Fail {
        em.discard_always();
    }
    for index in 0..8u8 {
        if used.coords & (1 << index) == 0 {
            continue;
        }
        let stq = em.input_stq(index);
        let coord_sizes = em.uniform(UniformField::CoordSizes, Some(u32::from(index)));
        let size = em.swizzle(coord_sizes, "xy");
        let texels_expr = em.regular_texels(stq, size);
        let texels = em.let_value(&format!("texels{index}"), texels_expr);
        let dx_expr = em.dpdx(texels.clone());
        let dx = em.let_value(&format!("dx{index}"), dx_expr);
        let dy_expr = em.dpdy(texels.clone());
        let dy = em.let_value(&format!("dy{index}"), dy_expr);
        let hundred_twenty_eight = em.f32_const(128.0);
        let scaled = em.mul(texels, hundred_twenty_eight);
        let floored = em.floor(scaled);
        let ints = em.cast_to_i32(floored);
        let st_expr = em.coord24(ints);
        let st = em.let_value(&format!("st{index}"), st_expr);
        ctx.dx[usize::from(index)] = dx;
        ctx.dy[usize::from(index)] = dy;
        ctx.st[usize::from(index)] = st;
    }
    for (slot, indirect) in key.indirect.iter().enumerate() {
        let Some(indirect) = indirect else {
            continue;
        };
        let base_coord = match indirect.coord {
            Some(coord) => ctx.st[usize::from(coord)].clone(),
            None => {
                let c = em.i32_const(0);
                em.vec_splat(Kind::I32, 2, c)
            }
        };
        let shift_parts = [
            em.u32_const(u32::from(indirect.shifts[0])),
            em.u32_const(u32::from(indirect.shifts[1])),
        ];
        let shift_vec = em.vec_make(ty(Kind::U32, 2), &shift_parts);
        let shifted = em.shr(base_coord, shift_vec);
        let sample = write_sample_shared(
            em,
            indirect.map,
            indirect.coord,
            shifted,
            indirect.shifts,
            1,
            false,
            key.lod_free_maps & (1 << indirect.map) != 0,
            &ctx,
        );
        let swizzled = em.swizzle(sample, "abg");
        let value = em.let_value(&format!("indirect{slot}"), swizzled);
        ctx.indirect[slot] = value;
    }
    for index in 0..2u8 {
        if !reads_raster(key, index) {
            continue;
        }
        let raster = em.input_raster(index);
        let floored = em.floor(raster);
        let ints = em.cast_to_i32(floored);
        let mask = em.i32_const(255);
        let mask_vec = em.vec_splat(Kind::I32, 4, mask);
        let masked = em.bit_and(ints, mask_vec);
        let raster = em.let_value(&format!("raster{index}"), masked);
        ctx.raster[usize::from(index)] = raster;
        ctx.raster_set[usize::from(index)] = true;
    }
    for index in 0..4u32 {
        let colours = em.uniform(UniformField::Colours, Some(index));
        ctx.regs[index as usize] =
            em.declare_var(&format!("reg{index}"), ty(Kind::I32, 4), Some(colours));
    }
    if key.z_texture.is_some() {
        ctx.z_texel = Some(em.declare_var("z_texel", ty(Kind::I32, 4), None));
    }
    let stage_count = key.stages.len();
    for (index, stage) in key.stages.iter().enumerate() {
        let capture_z = key.z_texture.is_some() && index + 1 == stage_count;
        emit_stage_shared(em, &mut ctx, index, stage, capture_z);
    }
    let last = key.stages.last().expect("decoded key has a stage");
    let colour_reg = em.load_var(&ctx.regs[usize::from(field(last.colour, 22, 3))]);
    let colour_rgb = em.swizzle(colour_reg, "rgb");
    let alpha_reg = em.load_var(&ctx.regs[usize::from(field(last.alpha, 22, 3))]);
    let alpha_component = em.component(alpha_reg, 'a');
    let result_parts = [colour_rgb, alpha_component];
    let result_vec = em.vec_make(ty(Kind::I32, 4), &result_parts);
    let mask = em.i32_const(255);
    let mask_vec = em.vec_splat(Kind::I32, 4, mask);
    let masked = em.bit_and(result_vec, mask_vec);
    let result = em.let_value("result", masked);
    alpha_test_shared(em, key, result.clone());
    if key.fog.is_some() || efb.truncate_depth || key.z_texture.is_some_and(|(_, op)| op == 1) {
        let z_input = if options.multisampled && writes_depth {
            em.input_sample_depth()
        } else {
            em.input_position_z()
        };
        let zero = em.f32_const(0.0);
        let one = em.f32_const(1.0);
        let clamped = em.clamp(z_input, zero, one);
        let fifteen = em.f32_const(16777215.0);
        let scaled = em.mul(clamped, fifteen);
        let half = em.f32_const(0.5);
        let shifted = em.add(scaled, half);
        let converted = em.cast_to_i32(shifted);
        let max = em.i32_hex(0xffffff);
        let min = em.min(max, converted);
        ctx.fragment_z = Some(em.let_value("fragment_z", min));
    }
    if let Some((z_type, z_op)) = key.z_texture {
        let z_texel = ctx.z_texel.clone().expect("z texture");
        let zt = em.load_var(&z_texel);
        let texel = match z_type {
            0 => em.component(zt, 'a'),
            1 => {
                let alpha = em.component(zt.clone(), 'a');
                let eight = em.u32_const(8);
                let shifted = em.shl(alpha, eight);
                let left = em.paren(shifted);
                let right = em.component(zt, 'r');
                let parts = [left, right];
                let joined = em.bit_or_list(&parts);
                em.paren(joined)
            }
            _ => {
                let r = em.component(zt.clone(), 'r');
                let sixteen = em.u32_const(16);
                let shifted_r = em.shl(r, sixteen);
                let left = em.paren(shifted_r);
                let g = em.component(zt.clone(), 'g');
                let eight = em.u32_const(8);
                let shifted_g = em.shl(g, eight);
                let middle = em.paren(shifted_g);
                let right = em.component(zt, 'b');
                let parts = [left, middle, right];
                let joined = em.bit_or_list(&parts);
                em.paren(joined)
            }
        };
        let z_offset = em.uniform(UniformField::ZOffset, None);
        let z_offset_x = em.component(z_offset, 'x');
        let mut sum = em.add(texel, z_offset_x);
        if z_op == 1 {
            sum = em.add(sum, ctx.fragment_z.clone().expect("fragment z"));
        }
        let sum_paren = em.paren(sum);
        let mask = em.i32_hex(0xffffff);
        let masked = em.bit_and(sum_paren, mask);
        ctx.z = Some(em.let_value("z", masked));
    } else if key.fog.is_some() || efb.truncate_depth {
        let fragment_z = ctx.fragment_z.clone().expect("fragment z");
        ctx.z = Some(em.let_value("z", fragment_z));
    }
    if key.fog.is_some() {
        let z = ctx.z.clone().expect("z value");
        ctx.fogged = Some(fog_block_shared(em, key, result.clone(), z));
    }
    let pixel_init = if key.fog.is_some() {
        let fogged = ctx.fogged.clone().expect("fogged pixel");
        let alpha = em.component(result, 'a');
        let parts = [fogged, alpha];
        em.vec_make(ty(Kind::I32, 4), &parts)
    } else {
        result
    };
    ctx.pixel = Some(em.declare_var("pixel", ty(Kind::I32, 4), Some(pixel_init)));
    if let Some(logic_constant) = efb.logic_constant {
        let value = em.i32_const(i32::from(logic_constant));
        let splat = em.vec_splat(Kind::I32, 4, value);
        let pixel = ctx.pixel.clone().expect("pixel");
        em.assign_var(&pixel, splat);
    } else if efb.invert_source {
        let two_fifty_five = em.i32_const(255);
        let white = em.vec_splat(Kind::I32, 4, two_fifty_five);
        let pixel = ctx.pixel.clone().expect("pixel");
        let loaded = em.load_var(&pixel);
        let inverted = em.sub(white, loaded);
        em.assign_var(&pixel, inverted);
    }
    if efb.repack {
        repack(em, &ctx, efb.format == Some(1));
    }
    let logic = em.logic_op();
    if logic != 0 {
        let pixel = ctx.pixel.clone().expect("pixel");
        let loaded = em.load_var(&pixel);
        let applied = logic_colour(em, logic, loaded);
        em.assign_var(&pixel, applied);
    }
    if efb.constant_alpha {
        let alpha_refs = em.uniform(UniformField::AlphaRefs, None);
        let alpha = em.component(alpha_refs, 'z');
        let pixel = ctx.pixel.clone().expect("pixel");
        em.set_component(&pixel, 'a', alpha);
    }
    if let Some(format) = efb.format {
        match format {
            1 => {
                let pixel = ctx.pixel.clone().expect("pixel");
                let loaded = em.load_var(&pixel);
                let mask_scalar = em.i32_const(252);
                let mask = em.vec_splat(Kind::I32, 4, mask_scalar);
                let masked_inner = em.bit_and(loaded.clone(), mask);
                let masked = em.paren(masked_inner);
                let shift_scalar = em.u32_const(6);
                let shift = em.vec_splat(Kind::U32, 4, shift_scalar);
                let shifted_inner = em.shr(loaded, shift);
                let shifted = em.paren(shifted_inner);
                let combined = em.bit_or(masked, shifted);
                em.assign_var(&pixel, combined);
            }
            2 => {
                let pixel = ctx.pixel.clone().expect("pixel");
                let loaded = em.load_var(&pixel);
                let mask_parts = [
                    em.i32_const(248),
                    em.i32_const(252),
                    em.i32_const(248),
                    em.i32_const(0),
                ];
                let mask_vec = em.vec_compact(ty(Kind::I32, 4), &mask_parts);
                let masked_inner = em.bit_and(loaded.clone(), mask_vec);
                let masked = em.paren(masked_inner);
                let shift_parts = [
                    em.u32_const(5),
                    em.u32_const(6),
                    em.u32_const(5),
                    em.u32_const(0),
                ];
                let shift_vec = em.vec_compact(ty(Kind::U32, 4), &shift_parts);
                let shifted_inner = em.shr(loaded, shift_vec);
                let shifted = em.paren(shifted_inner);
                let combined = em.bit_or(masked, shifted);
                em.assign_var(&pixel, combined);
                let pixel = ctx.pixel.clone().expect("pixel");
                {
                    let full = em.i32_const(255);
                    em.set_component(&pixel, 'a', full);
                }
            }
            _ => {
                let pixel = ctx.pixel.clone().expect("pixel");
                {
                    let full = em.i32_const(255);
                    em.set_component(&pixel, 'a', full);
                }
            }
        }
    }
    let pixel = ctx.pixel.clone().expect("pixel");
    let loaded_pixel = em.load_var(&pixel);
    let pixel_f = em.cast_to_f32(loaded_pixel);
    let full = em.f32_const(255.0);
    let mut output = em.div(pixel_f, full);
    if em.dual_source() {
        let original = em.let_value("original", output);
        em.declare_dual();
        em.store_secondary(original.clone());
        let alpha_refs = em.uniform(UniformField::AlphaRefs, None);
        let alpha_component = em.component(alpha_refs, 'z');
        let alpha = em.cast_s32_to_u32(alpha_component);
        let widened = widen_copy(em, alpha, 6);
        let stored_f = em.cast_to_f32(widened);
        let full = em.f32_const(255.0);
        let stored = em.div(stored_f, full);
        let rgb = em.swizzle(original, "rgb");
        let parts = [rgb, stored];
        output = em.vec_make(ty(Kind::F32, 4), &parts);
    }
    if writes_depth {
        let depth_expr = if efb.colour_from_depth {
            let pixel = em.load_var(&pixel);
            let r = em.component(pixel.clone(), 'r');
            let sixteen = em.u32_const(16);
            let shifted_r = em.shl(r, sixteen);
            let left = em.paren(shifted_r);
            let g = em.component(pixel.clone(), 'g');
            let eight = em.u32_const(8);
            let shifted_g = em.shl(g, eight);
            let middle = em.paren(shifted_g);
            let b = em.component(pixel, 'b');
            let parts = [left, middle, b];
            let joined = em.bit_or_list(&parts);
            em.paren(joined)
        } else if efb.truncate_depth {
            let z = ctx.z.clone().expect("z value");
            let mask = em.i32_hex(0xffff00);
            let masked = em.bit_and(z, mask);
            em.paren(masked)
        } else {
            ctx.z.clone().expect("z value")
        };
        let depth = em.normalize_depth(depth_expr);
        em.return_outputs(output, Some(depth));
    } else {
        em.return_outputs(output, None);
    }
}

pub(crate) fn emit_module_wgsl(
    key: &Key,
    options: ModuleOptions,
    features: NativeFeatures,
) -> String {
    let efb = options.efb;
    let used = used_maps_and_coords(key);
    let mut out = String::from(UNIFORMS_WGSL);
    for index in 0..8u8 {
        if used.maps & (1 << index) == 0 {
            continue;
        }
        let _ = writeln!(
            out,
            "@group(0) @binding({}) var map{index}: texture_2d<f32>;",
            index + 1
        );
        let _ = writeln!(
            out,
            "@group(0) @binding({}) var sampler{index}: sampler;",
            index + 9
        );
        let _ = writeln!(
            out,
            "@group(0) @binding({}) var min{index}: sampler;",
            index + 25
        );
    }
    interface_text(
        &mut out,
        TextDialect::Wgsl,
        options.multisampled,
        options.inputs,
    );
    if used.maps != 0 {
        out.push_str(include_str!("lod.wgsl"));
    }
    if options.anisotropic_maps != 0 {
        out.push_str(include_str!("anisotropy.wgsl"));
    }
    let direct_maps = if options.replacements {
        key.direct_colour_maps()
    } else {
        0
    };
    for map in 0..8u8 {
        if direct_maps & (1 << map) == 0 {
            continue;
        }
        let anisotropic = options.anisotropy > 1 && options.anisotropic_maps & (1 << map) != 0;
        let _ = writeln!(
            out,
            "@group(0) @binding({}) var replacement{map}: texture_2d<f32>;",
            17 + map
        );
        let args = if anisotropic {
            "dx: vec2<f32>, dy: vec2<f32>"
        } else {
            "lod: i32, mode: u32"
        };
        let _ = writeln!(
            out,
            "fn sample_direct{map}(uv: vec2<f32>, {args}) -> vec4<f32> {{"
        );
        let _ = write!(
            out,
            "    if ((u.z_offset.w & {}) != 0) {{\n        return ",
            1u32 << map
        );
        if anisotropic {
            let _ = write!(
                out,
                "anisotropic(replacement{map}, sampler{map}, uv, dx, dy, {}.0, u.map_sizes[{map}].xy)",
                options.anisotropy
            );
        } else {
            let _ = write!(
                out,
                "sample_lod(replacement{map}, sampler{map}, min{map}, uv, lod, mode)"
            );
        }
        out.push_str(";\n    }\n    return ");
        if anisotropic {
            let _ = write!(
                out,
                "anisotropic(map{map}, sampler{map}, uv, dx, dy, {}.0, vec2<f32>(textureDimensions(map{map})))",
                options.anisotropy
            );
        } else {
            let _ = write!(
                out,
                "sample_lod(map{map}, sampler{map}, min{map}, uv, lod, mode)"
            );
        }
        out.push_str(";\n}\n");
    }
    let any_stage_coord = key.stages.iter().any(|stage| stage.coord.is_some());
    if any_stage_coord || used.coords != 0 {
        out.push_str(COORD_HELPERS_WGSL);
    }
    if key.fog.is_some() {
        out.push_str(ZERO_NAN_WGSL);
    }
    let writes_depth = writes_frag_depth(key, efb);
    if writes_depth {
        out.push_str("struct FragmentOut {\n    @location(0) colour: vec4<f32>,\n    @builtin(frag_depth) depth: f32,\n}\n\n");
    }
    let return_type = if writes_depth {
        "FragmentOut"
    } else {
        "@location(0) vec4<f32>"
    };
    let _ = writeln!(
        out,
        "@fragment\nfn fs_main(in: VertexOut) -> {return_type} {{"
    );
    let mut text = TextEmitter::new(TextDialect::Wgsl, 4);
    text.dual_source = features.dual_source;
    text.logic_op = features.logic_op;
    text.ordered_fetch = features.ordered_fetch;
    emit_fragment_body(&mut text, key, options);
    out.push_str(&text.finish());
    out.push_str("}\n");
    out
}

pub(crate) fn general_wgsl_emit(multisampled: bool) -> String {
    let z_line = "    z_offset: vec4<i32>,";
    let split = UNIFORMS_WGSL.find(z_line).expect("uniforms z_offset") + z_line.len();
    let mut out = String::new();
    out.push_str(&UNIFORMS_WGSL[..split]);
    out.push_str(
        "\n    control: vec4<u32>,\n    indirect: vec4<u32>,\n    stages: array<vec4<u32>,16>,",
    );
    out.push_str(&UNIFORMS_WGSL[split..]);
    interface_text(&mut out, TextDialect::Wgsl, multisampled, VertexInputs::ALL);
    out.push_str(COORD_HELPERS_WGSL);
    out.push_str(ZERO_NAN_WGSL);
    for i in 0..8u8 {
        let _ = writeln!(
            out,
            "@group(0) @binding({}) var map{i}: texture_2d<f32>;",
            i + 1
        );
        let _ = writeln!(
            out,
            "@group(0) @binding({}) var sampler{i}: sampler;",
            i + 9
        );
        let _ = writeln!(out, "@group(0) @binding({}) var min{i}: sampler;", i + 25);
    }
    out.push_str(include_str!("lod.wgsl"));
    let source = include_str!("general.wgsl");
    let cases_at = source.find("// MAP_CASES").expect("map cases");
    let coords_at = source.find("// COORDS").expect("coords");
    let depth_at = source
        .find("@fragment fn fs_depth")
        .expect("general depth entry");
    assert!(cases_at < coords_at && coords_at < depth_at);
    out.push_str(&source[..cases_at]);
    for i in 0..8u8 {
        let _ = write!(
            out,
            "case {i}u: {{\n            texel = sample_lod(map{i}, sampler{i}, min{i}, uv, lod, mode);\n        }}\n"
        );
    }
    out.push_str(&source[cases_at + "// MAP_CASES".len()..coords_at]);
    for i in 0..8u8 {
        let _ = writeln!(
            out,
            "coords[{i}] = coordinate(in.stq{i},u.coord_sizes[{i}].xy);"
        );
    }
    out.push_str(&source[coords_at + "// COORDS".len()..depth_at]);
    let rest = &source[depth_at..];
    if multisampled {
        out.push_str(&rest.replace("in.position.z", "in.sample_depth"));
    } else {
        out.push_str(rest);
    }
    out
}

/// Generates a complete WGSL module with `vs_main` and `fs_main` entry points.
pub fn wgsl(key: &Key) -> String {
    efb_wgsl(key, EfbOutput::default())
}

pub fn efb_wgsl(key: &Key, efb: EfbOutput) -> String {
    enhanced_efb_wgsl(key, efb, 1, 0, false, false)
}

/// Window-only variants. Anisotropy is a software footprint integration over the ordinary
/// sampler, so minification, mip selection and wrap remain independently configurable.
pub fn enhanced_efb_wgsl(
    key: &Key,
    efb: EfbOutput,
    anisotropy: u8,
    anisotropic_maps: u8,
    multisampled: bool,
    replacements: bool,
) -> String {
    module_wgsl(
        key,
        efb,
        anisotropy,
        anisotropic_maps,
        multisampled,
        replacements,
        VertexInputs::ALL,
    )
}

/// [`enhanced_efb_wgsl`] with a vertex interface of only the values the pixel shader reads
/// ([`VertexInputs::of`]). Its vertex buffers need at least those inputs, at their locations;
/// the XF vertex shader's full output also feeds it. The pixels are the same.
pub fn trimmed_efb_wgsl(
    key: &Key,
    efb: EfbOutput,
    anisotropy: u8,
    anisotropic_maps: u8,
    multisampled: bool,
    replacements: bool,
) -> String {
    module_wgsl(
        key,
        efb,
        anisotropy,
        anisotropic_maps,
        multisampled,
        replacements,
        vertex_inputs(key),
    )
}

#[allow(clippy::too_many_arguments)]
fn module_wgsl(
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
    emit_module_wgsl(key, options, NativeFeatures::default())
}

/// Spec 04d. The general shader shares the specialised path's interpolators, coordinate
/// arithmetic and uniform prefix.
pub fn general_wgsl(multisampled: bool) -> String {
    general_wgsl_emit(multisampled)
}
