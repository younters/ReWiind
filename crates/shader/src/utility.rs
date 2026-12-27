//! Full-screen utility passes: fill, crop, field extraction, presentation, weave, EFB copies
//! and overlay. The body is shared between the text (WGSL/MSL) and SPIR-V emitters.

use crate::emit::{
    Emit, Kind, LoopToken, TextDialect, TextEmitter, Ty, UtilityDefault, Val, Var, ty, widen_copy,
};

/// Full-screen passes for EFB and VI operations (specs/04a-gpu.md and
/// specs/04c-display-enhancements.md). The variant determines the binding interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Utility {
    Fill,
    ColourFill,
    Crop,
    Field,
    /// A field from rows of two images, one above the other.
    Join,
    Present,
    DisplayNearest,
    DisplaySharp,
    DisplaySpatial,
    DisplaySpatialPrepared,
    DisplayFlat,
    DisplayEasu,
    DisplayRcas,
    Weave,
    Copy,
    CopyMs,
    Overlay,
}

impl Utility {
    pub(crate) fn is_copy(self) -> bool {
        matches!(self, Self::Copy | Self::CopyMs)
    }

    pub(crate) fn is_display(self) -> bool {
        matches!(
            self,
            Self::DisplayNearest
                | Self::DisplaySharp
                | Self::DisplaySpatial
                | Self::DisplaySpatialPrepared
                | Self::DisplayEasu
                | Self::DisplayRcas
        )
    }

    pub(crate) fn uses_uv(self) -> bool {
        self.is_display() || matches!(self, Self::Present | Self::Weave | Self::Overlay)
    }

    pub(crate) fn uniform_type(self) -> Ty {
        ty(
            if matches!(self, Self::Fill | Self::ColourFill) || self.is_display() {
                Kind::F32
            } else {
                Kind::U32
            },
            4,
        )
    }

    pub(crate) fn uniform_count(self) -> u32 {
        match self {
            Self::Copy | Self::CopyMs => 4,
            Self::Fill | Self::ColourFill | Self::Join => 2,
            Self::Field
            | Self::Crop
            | Self::DisplayNearest
            | Self::DisplaySharp
            | Self::DisplaySpatial
            | Self::DisplaySpatialPrepared
            | Self::DisplayEasu
            | Self::DisplayRcas => 1,
            Self::Present | Self::Weave | Self::Overlay | Self::DisplayFlat => 0,
        }
    }

    pub(crate) fn uniform_binding(self) -> u32 {
        match self {
            Self::Copy
            | Self::CopyMs
            | Self::DisplayNearest
            | Self::DisplaySharp
            | Self::DisplaySpatial
            | Self::DisplaySpatialPrepared
            | Self::DisplayEasu
            | Self::DisplayRcas => 2,
            Self::Fill | Self::ColourFill => 0,
            Self::Field | Self::Crop | Self::Join => 1,
            Self::Present | Self::Weave | Self::Overlay | Self::DisplayFlat => {
                panic!("sampled pass has no uniform buffer")
            }
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct UtilityInputs {
    pub position: Val,
    pub uv: Val,
    pub params: [Val; 4],
    pub srgb: Val,
    pub has_srgb: bool,
    pub overrides: CopyOverrides,
}

pub(crate) fn utility_present<E: Emit + ?Sized>(
    em: &mut E,
    kind: Utility,
    input: &UtilityInputs,
) -> Val {
    let pixel = em.declare_var("pixel", ty(Kind::F32, 4), None);
    if kind == Utility::Present {
        let sampled = em.utility_sample(0, input.uv.clone(), false);
        em.assign_var(&pixel, sampled);
    } else {
        let height_value = em.present_height();
        let height = em.let_value("height", height_value);
        let two = em.u32_const(2);
        let rows_expr = em.mul(height.clone(), two);
        let rows = em.let_value("rows", rows_expr);
        let uv_y = em.component(input.uv.clone(), 'y');
        let rows_f = em.cast_to_f32(rows.clone());
        let y = em.mul(uv_y, rows_f);
        let y_u32 = em.float_to_u32(y);
        let one = em.u32_const(1);
        let rows_minus_one = em.sub(rows.clone(), one);
        let row_expr = em.min(y_u32, rows_minus_one);
        let row = em.let_value("row", row_expr);
        let two = em.u32_const(2);
        let row_half = em.div(row.clone(), two);
        let centre_base = em.cast_to_f32(row_half);
        let half = em.f32_const(0.5);
        let centre = em.add(centre_base, half);
        let centre_paren = em.paren(centre);
        let height_f = em.cast_to_f32(height);
        let at_y = em.div(centre_paren, height_f);
        let at_x = em.component(input.uv.clone(), 'x');
        let at_parts = [at_x, at_y];
        let at_expr = em.vec_make(ty(Kind::F32, 2), &at_parts);
        let at = em.let_value("at", at_expr);
        let two = em.u32_const(2);
        let row_mod = em.rem(row, two);
        let zero = em.u32_const(0);
        let even = em.cmp("==", row_mod, zero);
        em.if_start(even);
        let sampled = em.utility_sample(0, at.clone(), true);
        em.assign_var(&pixel, sampled);
        em.else_start();
        let sampled = em.utility_sample(2, at, true);
        em.assign_var(&pixel, sampled);
        em.end_if();
    }
    let pixel_loaded = em.load_var(&pixel);
    let pixel_rgb = em.swizzle(pixel_loaded, "rgb");
    let rgb = em.declare_var("rgb", ty(Kind::F32, 3), Some(pixel_rgb));
    if input.has_srgb {
        em.if_start(input.srgb.clone());
        let value = em.load_var(&rgb);
        let linear_divisor = em.f32_const(12.92);
        let linear = em.div(value.clone(), linear_divisor);
        let offset = em.f32_const(0.055);
        let shifted = em.add(value.clone(), offset);
        let shifted_paren = em.paren(shifted);
        let scale = em.f32_const(1.055);
        let base = em.div(shifted_paren, scale);
        let exponent_scalar = em.f32_const(2.4);
        let exponent = em.vec_splat(Kind::F32, 3, exponent_scalar);
        let power = em.utility_pow(base, exponent);
        let threshold_scalar = em.f32_const(0.04045);
        let threshold = em.vec_splat(Kind::F32, 3, threshold_scalar);
        let cond = em.cmp(">=", value, threshold);
        let selected = em.select(linear, power, cond);
        em.assign_var(&rgb, selected);
        em.end_if();
    }
    let rgb_value = em.load_var(&rgb);
    let one = em.f32_const(1.0);
    let parts = [rgb_value, one];
    em.vec_make(ty(Kind::F32, 4), &parts)
}

/// Dynamic copies read the same values from the parameter block that specialised
/// copies receive as pipeline constants. Keep their names and IDs stable for reflection.
#[derive(Clone, Default)]
pub(crate) struct CopyConfig {
    pub rect: Val,
    pub weights: Val,
    pub formats: Val,
    pub scale: Val,
    pub step: Val,
    pub vertical: Val,
    pub source: Val,
    pub format: Val,
    pub control: Val,
    pub filter: Val,
    pub wide: Val,
    pub msaa: bool,
}

#[derive(Clone, Default)]
pub(crate) struct CopyOverrides {
    pub dynamic: Val,
    pub wide: Val,
    pub scale: Val,
    pub step: Val,
    pub vertical: Val,
    pub source: Val,
    pub format: Val,
    pub control: Val,
    pub filter: Val,
}

impl CopyOverrides {
    pub(crate) fn declare<E: Emit + ?Sized>(em: &mut E) -> Self {
        Self {
            dynamic: em.utility_constant(0, "dynamic_copy", UtilityDefault::Bool(false)),
            wide: em.utility_constant(1, "wide_copy", UtilityDefault::Bool(false)),
            scale: em.utility_constant(2, "efb_scale", UtilityDefault::U32(1)),
            step: em.utility_constant(3, "copy_step", UtilityDefault::U32(1)),
            vertical: em.utility_constant(4, "frame_scale", UtilityDefault::U32(256)),
            source: em.utility_constant(5, "source_format", UtilityDefault::U32(0)),
            format: em.utility_constant(6, "copy_format", UtilityDefault::U32(16)),
            control: em.utility_constant(7, "copy_control", UtilityDefault::U32(0)),
            filter: em.utility_constant(8, "copy_filter", UtilityDefault::Bool(true)),
        }
    }

    pub(crate) fn resolve<E: Emit + ?Sized>(
        &self,
        em: &mut E,
        p: &[Val; 4],
        msaa: bool,
    ) -> CopyConfig {
        let px = em.component(p[2].clone(), 'x');
        let pz = em.component(p[2].clone(), 'z');
        let side_weights_inner = em.bit_or(px, pz);
        let side_weights = em.paren(side_weights_inner);
        let zero = em.u32_const(0);
        let has_filter_cond = em.cmp("!=", side_weights, zero);
        let p1x = em.component(p[1].clone(), 'x');
        let scale_inner = em.select(self.scale.clone(), p1x, self.dynamic.clone());
        let scale = em.let_value("scale", scale_inner);
        let p1y = em.component(p[1].clone(), 'y');
        let step_inner = em.select(self.step.clone(), p1y, self.dynamic.clone());
        let step = em.let_value("step_size", step_inner);
        let p1z = em.component(p[1].clone(), 'z');
        let vertical_inner = em.select(self.vertical.clone(), p1z, self.dynamic.clone());
        let vertical = em.let_value("vertical", vertical_inner);
        let p3x = em.component(p[3].clone(), 'x');
        let source_inner = em.select(self.source.clone(), p3x, self.dynamic.clone());
        let source = em.let_value("source_format_id", source_inner);
        let p3y = em.component(p[3].clone(), 'y');
        let format_inner = em.select(self.format.clone(), p3y, self.dynamic.clone());
        let format = em.let_value("format_id", format_inner);
        let p1w = em.component(p[1].clone(), 'w');
        let control_inner = em.select(self.control.clone(), p1w, self.dynamic.clone());
        let control = em.let_value("control", control_inner);
        let filter_inner = em.select(self.filter.clone(), has_filter_cond, self.dynamic.clone());
        let filter = em.let_value("filter_enabled", filter_inner);
        CopyConfig {
            rect: p[0].clone(),
            weights: p[2].clone(),
            formats: p[3].clone(),
            scale,
            step,
            vertical,
            source,
            format,
            control,
            filter,
            wide: self.wide.clone(),
            msaa,
        }
    }
}

/// Counted loops for the sample resolve and the one- or two-texel copy footprint.
pub(crate) struct UtilityLoop {
    pub counter: Var,
    pub token: LoopToken,
}

impl UtilityLoop {
    pub(crate) fn begin<E: Emit + ?Sized>(em: &mut E, name: &str, limit: Val) -> Self {
        let zero = em.u32_const(0);
        let counter = em.declare_var(name, ty(Kind::U32, 1), Some(zero));
        let token = em.loop_begin(&counter, name, limit);
        Self { counter, token }
    }

    pub(crate) fn end<E: Emit + ?Sized>(&self, em: &mut E) {
        em.loop_increment_begin(&self.token);
        let loaded = em.load_var(&self.counter);
        let one = em.u32_const(1);
        let next = em.add(loaded, one);
        em.assign_var(&self.counter, next);
        em.loop_increment_end(&self.token);
    }
}

pub(crate) fn packed_rgb<E: Emit + ?Sized>(
    em: &mut E,
    c: &Val,
    widths: [u32; 3],
    alpha: Val,
) -> Val {
    let r = em.component(c.clone(), 'r');
    let r = widen_copy(em, r, widths[0]);
    let g = em.component(c.clone(), 'g');
    let g = widen_copy(em, g, widths[1]);
    let b = em.component(c.clone(), 'b');
    let b = widen_copy(em, b, widths[2]);
    let parts = [r, g, b, alpha];
    em.vec_make(ty(Kind::U32, 4), &parts)
}

fn decode_copy_colour<E: Emit + ?Sized>(em: &mut E, source: &Val, pixel: Val) -> Val {
    let full = em.f32_const(255.0);
    let scaled = em.mul(pixel, full);
    let rounded = em.round(scaled);
    let converted = em.float_to_u32(rounded);
    let c = em.let_value("texel", converted);
    let full = em.u32_const(255);
    let result = em.declare_var("decoded", ty(Kind::U32, 4), None);
    let one = em.u32_const(1);
    let is_six = em.cmp("==", source.clone(), one);
    em.if_start(is_six);
    let alpha = em.component(c.clone(), 'a');
    let alpha = widen_copy(em, alpha, 6);
    let value = packed_rgb(em, &c, [6, 6, 6], alpha);
    em.assign_var(&result, value);
    em.else_if_start();
    let two = em.u32_const(2);
    let is_rgb565 = em.cmp("==", source.clone(), two);
    em.else_if_cond(is_rgb565);
    let value = packed_rgb(em, &c, [5, 6, 5], full.clone());
    em.assign_var(&result, value);
    em.else_start();
    let rgb = em.swizzle(c, "rgb");
    let parts = [rgb, full];
    let value = em.vec_make(ty(Kind::U32, 4), &parts);
    em.assign_var(&result, value);
    em.end_if();
    em.load_var(&result)
}

fn in_copy_bounds<E: Emit + ?Sized>(em: &mut E, at: &Val, size: &Val) -> Val {
    let at_x = em.component(at.clone(), 'x');
    let size_x = em.component(size.clone(), 'x');
    let x = em.cmp("<", at_x, size_x);
    let at_y = em.component(at.clone(), 'y');
    let size_y = em.component(size.clone(), 'y');
    let y = em.cmp("<", at_y, size_y);
    let x = em.paren(x);
    let y = em.paren(y);
    em.logical("&&", x, y)
}

/// Coordinates are unsigned. A filter tap above row zero wraps to a large coordinate
/// and fails the bounds check. Add the source origin before testing it.
pub(crate) fn sample_copy<E: Emit + ?Sized>(
    em: &mut E,
    cfg: &CopyConfig,
    offset: Val,
    name: &str,
) -> Val {
    let t = ty(Kind::U32, 4);
    let zero = em.u32_const(0);
    let full = em.u32_const(255);
    let one = em.u32_const(1);
    let source_is_one = em.cmp("==", cfg.source.clone(), one);
    let alpha = em.select(full, zero.clone(), source_is_one);
    let parts = [zero.clone(), zero.clone(), zero.clone(), alpha];
    let init = em.vec_make(t, &parts);
    let result = em.declare_var(name, t, Some(init));
    em.block_start();
    let rect_xy = em.swizzle(cfg.rect.clone(), "xy");
    let origin_init = em.mul(rect_xy, cfg.scale.clone());
    let origin = em.declare_var("origin", ty(Kind::U32, 2), Some(origin_init));
    em.if_start(cfg.wide.clone());
    let formats_z = em.component(cfg.formats.clone(), 'z');
    em.set_component(&origin, 'x', formats_z);
    em.end_if();
    let loaded_origin = em.load_var(&origin);
    let offset_paren = em.paren(offset);
    let at_expr = em.add(loaded_origin, offset_paren);
    let at = em.let_value("source_at", at_expr);
    let size_expr = em.utility_dimensions(0, cfg.msaa);
    let size = em.let_value("colour_size", size_expr);
    let bounds = in_copy_bounds(em, &at, &size);
    em.if_start(bounds);
    let three = em.u32_const(3);
    let is_depth = em.cmp("==", cfg.source.clone(), three);
    em.if_start(is_depth);
    let depth_size_expr = em.utility_dimensions(1, false);
    let depth_size = em.let_value("depth_size", depth_size_expr);
    let depth_bounds = in_copy_bounds(em, &at, &depth_size);
    em.if_start(depth_bounds);
    let depth = em.copy_depth(at.clone());
    em.assign_var(&result, depth);
    em.end_if();
    em.else_start();
    if cfg.msaa {
        let count_expr = em.utility_samples();
        let count = em.let_value("samples", count_expr);
        let zero_vec_scalar = em.u32_const(0);
        let zero_vec = em.vec_splat(Kind::U32, 4, zero_vec_scalar);
        let sum = em.declare_var("sum", t, Some(zero_vec));
        let loop_ = UtilityLoop::begin(em, "sample_index", count.clone());
        let sample_index = em.load_var(&loop_.counter);
        let pixel = em.utility_load(0, at.clone(), Some(sample_index));
        let decoded = decode_copy_colour(em, &cfg.source, pixel);
        let loaded_sum = em.load_var(&sum);
        let total = em.add(loaded_sum, decoded);
        em.assign_var(&sum, total);
        loop_.end(em);
        let loaded_sum = em.load_var(&sum);
        let two = em.u32_const(2);
        let half = em.div(count.clone(), two);
        let rounded = em.add(loaded_sum, half);
        let rounded_paren = em.paren(rounded);
        let average = em.div(rounded_paren, count);
        em.assign_var(&result, average);
    } else {
        let pixel = em.utility_load(0, at.clone(), None);
        let decoded = decode_copy_colour(em, &cfg.source, pixel);
        em.assign_var(&result, decoded);
    }
    em.end_if();
    em.end_if();
    em.block_end();
    em.load_var(&result)
}

fn copy_flag<E: Emit + ?Sized>(em: &mut E, control: &Val, mask: u32) -> Val {
    let mask_val = em.u32_const(mask);
    let masked = em.bit_and(control.clone(), mask_val);
    let masked = em.paren(masked);
    let zero = em.u32_const(0);
    em.cmp("!=", masked, zero)
}

pub(crate) fn filter_copy<E: Emit + ?Sized>(em: &mut E, cfg: &CopyConfig, at: Val) -> Val {
    let current = sample_copy(em, cfg, at.clone(), "current");
    let weights_y = em.component(cfg.weights.clone(), 'y');
    let weighted_init = em.mul(current, weights_y);
    let sum = em.declare_var("weighted", ty(Kind::U32, 4), Some(weighted_init));
    em.if_start(cfg.filter.clone());
    let x = em.component(at.clone(), 'x');
    let y = em.component(at.clone(), 'y');
    let phase_expr = em.rem(y.clone(), cfg.scale.clone());
    let phase = em.let_value("phase", phase_expr);
    let top_init = em.sub(y.clone(), cfg.scale.clone());
    let top = em.declare_var("top", ty(Kind::U32, 1), Some(top_init));
    let flag = copy_flag(em, &cfg.control, 1);
    let flag = em.paren(flag);
    let less = em.cmp("<", y.clone(), cfg.scale.clone());
    let less = em.paren(less);
    let cond = em.logical("&&", flag, less);
    em.if_start(cond);
    em.assign_var(&top, phase.clone());
    em.end_if();
    let bottom_init = em.add(y.clone(), cfg.scale.clone());
    let bottom = em.declare_var("bottom", ty(Kind::U32, 1), Some(bottom_init));
    let flag = copy_flag(em, &cfg.control, 2);
    em.if_start(flag);
    let rect_w = em.component(cfg.rect.clone(), 'w');
    let one = em.u32_const(1);
    let last_inner = em.sub(rect_w, one);
    let last_paren = em.paren(last_inner);
    let last = em.mul(last_paren, cfg.scale.clone());
    let last_phase = em.add(last, phase.clone());
    let loaded_bottom = em.load_var(&bottom);
    let min = em.copy_signed_min(loaded_bottom, last_phase);
    em.assign_var(&bottom, min);
    em.end_if();
    let loaded_top = em.load_var(&top);
    let top_parts = [x.clone(), loaded_top];
    let top_at = em.vec_make(ty(Kind::U32, 2), &top_parts);
    let above = sample_copy(em, cfg, top_at, "above");
    let loaded_bottom = em.load_var(&bottom);
    let bottom_parts = [x, loaded_bottom];
    let bottom_at = em.vec_make(ty(Kind::U32, 2), &bottom_parts);
    let below = sample_copy(em, cfg, bottom_at, "below");
    let weights_x = em.component(cfg.weights.clone(), 'x');
    let weights_z = em.component(cfg.weights.clone(), 'z');
    let above_weighted = em.mul(above, weights_x);
    let below_weighted = em.mul(below, weights_z);
    let sides = em.add(above_weighted, below_weighted);
    let loaded_sum = em.load_var(&sum);
    let total = em.add(loaded_sum, sides);
    em.assign_var(&sum, total);
    em.end_if();
    let loaded_sum = em.load_var(&sum);
    let sixty_four = em.u32_const(64);
    let divided = em.div(loaded_sum, sixty_four);
    let max_scalar = em.u32_const(255);
    let max = em.vec_splat(Kind::U32, 4, max_scalar);
    em.min(max, divided)
}

// The swizzle names are also the literal vector shuffle masks. Z24 arrives
// high byte first (r, g, b). See specs/02b-drawing.md:220-224.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyRule {
    Rgba,
    Rrrr,
    Gggg,
    Bbbb,
    Aaaa,
    Rrra,
    Rrrg,
    Gggb,
    Gggr,
    Bbbg,
    I4,
    Ia4,
    Rgb565,
    Rgb5a3,
}

impl CopyRule {
    fn name(self) -> &'static str {
        match self {
            Self::Rgba => "rgba",
            Self::Rrrr => "rrrr",
            Self::Gggg => "gggg",
            Self::Bbbb => "bbbb",
            Self::Aaaa => "aaaa",
            Self::Rrra => "rrra",
            Self::Rrrg => "rrrg",
            Self::Gggb => "gggb",
            Self::Gggr => "gggr",
            Self::Bbbg => "bbbg",
            Self::I4 => "i4",
            Self::Ia4 => "ia4",
            Self::Rgb565 => "rgb565",
            Self::Rgb5a3 => "rgb5a3",
        }
    }
}

pub(crate) fn copy_rule(depth: bool, id: u32) -> CopyRule {
    match id {
        0 => CopyRule::I4,
        1 | 8 => CopyRule::Rrrr,
        2 => {
            if depth {
                CopyRule::Rgba
            } else {
                CopyRule::Ia4
            }
        }
        3 => {
            if depth {
                CopyRule::Gggr
            } else {
                CopyRule::Rrra
            }
        }
        4 => {
            if depth {
                CopyRule::Rgba
            } else {
                CopyRule::Rgb565
            }
        }
        5 => {
            if depth {
                CopyRule::Rgba
            } else {
                CopyRule::Rgb5a3
            }
        }
        6 => CopyRule::Rgba,
        7 => {
            if depth {
                CopyRule::Rgba
            } else {
                CopyRule::Aaaa
            }
        }
        9 => CopyRule::Gggg,
        10 => CopyRule::Bbbb,
        11 => CopyRule::Rrrg,
        12 => {
            if depth {
                CopyRule::Bbbg
            } else {
                CopyRule::Gggb
            }
        }
        _ => panic!("invalid copy format"),
    }
}

pub(crate) fn format_copy<E: Emit + ?Sized>(
    em: &mut E,
    output: &Var,
    format: Val,
    depth: bool,
    rule_for: fn(bool, u32) -> CopyRule,
) {
    let loaded = em.load_var(output);
    let c = em.let_value("channels", loaded);
    let r = em.component(c.clone(), 'r');
    let a = em.component(c.clone(), 'a');
    let full = em.u32_const(255);
    for id in 0..13u32 {
        let rule = rule_for(depth, id);
        if rule == CopyRule::Rgba {
            continue;
        }
        let id_val = em.u32_const(id);
        let cond = em.cmp("==", format.clone(), id_val);
        em.if_start(cond);
        match rule {
            CopyRule::I4 => {
                let widened = widen_copy(em, r.clone(), 4);
                let value = em.vec_splat(Kind::U32, 4, widened);
                em.assign_var(output, value);
            }
            CopyRule::Ia4 => {
                let r_wide = widen_copy(em, r.clone(), 4);
                let rgb = em.vec_splat(Kind::U32, 3, r_wide);
                let alpha = widen_copy(em, a.clone(), 4);
                let parts = [rgb, alpha];
                let value = em.vec_make(ty(Kind::U32, 4), &parts);
                em.assign_var(output, value);
            }
            CopyRule::Rgb565 => {
                let value = packed_rgb(em, &c, [5, 6, 5], full.clone());
                em.assign_var(output, value);
            }
            CopyRule::Rgb5a3 => {
                let threshold = em.u32_const(224);
                let opaque = em.cmp(">=", a.clone(), threshold);
                em.if_start(opaque);
                let value = packed_rgb(em, &c, [5, 5, 5], full.clone());
                em.assign_var(output, value);
                em.else_start();
                let five = em.u32_const(5);
                let hi_expr = em.shr(a.clone(), five);
                let hi = em.let_value("alpha3", hi_expr);
                let five = em.u32_const(5);
                let hi5 = em.shl(hi.clone(), five.clone());
                let hi5 = em.paren(hi5);
                let two = em.u32_const(2);
                let hi2 = em.shl(hi.clone(), two);
                let hi2 = em.paren(hi2);
                let one = em.u32_const(1);
                let hi1 = em.shr(hi, one);
                let hi1 = em.paren(hi1);
                let left_inner = em.bit_or(hi5, hi2);
                let left = em.bit_or(left_inner, hi1);
                let alpha = em.paren(left);
                let value = packed_rgb(em, &c, [4, 4, 4], alpha);
                em.assign_var(output, value);
                em.end_if();
            }
            _ => {
                let value = em.swizzle(c.clone(), rule.name());
                em.assign_var(output, value);
            }
        }
        em.end_if();
    }
}

fn utility_copy<E: Emit + ?Sized>(em: &mut E, kind: Utility, input: &UtilityInputs) {
    let cfg = input
        .overrides
        .resolve(em, &input.params, kind == Utility::CopyMs);
    let zero = em.u32_const(0);
    let t = ty(Kind::U32, 2);
    let scale = cfg.scale.clone();
    let step = cfg.step.clone();
    let scale_zero = em.cmp("==", scale, zero.clone());
    let scale_zero = em.paren(scale_zero);
    let step_zero = em.cmp("==", step.clone(), zero.clone());
    let step_zero = em.paren(step_zero);
    let two = em.u32_const(2);
    let step_big = em.cmp(">", step, two);
    let step_big = em.paren(step_big);
    let step_bad = em.logical("||", step_zero, step_big);
    let step_bad = em.paren(step_bad);
    let cond = em.logical("||", scale_zero, step_bad);
    em.if_start(cond);
    let zero_f = em.f32_const(0.0);
    let zero_vec = em.vec_splat(Kind::F32, 4, zero_f);
    em.return_outputs(zero_vec, None);
    em.end_if();
    let position_xy = em.swizzle(input.position.clone(), "xy");
    let xy_expr = em.float_to_u32(position_xy);
    let xy = em.let_value("xy", xy_expr);
    let xy_y = em.component(xy.clone(), 'y');
    let row_num = em.mul(xy_y, cfg.vertical.clone());
    let row_div = em.u32_const(256);
    let row = em.div(row_num, row_div);
    let xy_x = em.component(xy, 'x');
    let coord_parts = [xy_x, row];
    let coord_expr = em.vec_make(t, &coord_parts);
    let coord = em.let_value("coord", coord_expr);
    let coord_scale = em.div(coord.clone(), cfg.scale.clone());
    let coord_step = em.mul(coord_scale, cfg.step.clone());
    let coord_step_scale = em.mul(coord_step, cfg.scale.clone());
    let coord_rem = em.rem(coord, cfg.scale.clone());
    let at_expr = em.add(coord_step_scale, coord_rem);
    let at = em.let_value("at", at_expr);
    let zero_vec = em.vec_splat(Kind::U32, 4, zero.clone());
    let c = em.declare_var("c", ty(Kind::U32, 4), Some(zero_vec));
    let three = em.u32_const(3);
    let depth = em.cmp("==", cfg.source.clone(), three);
    let depth_paren = em.paren(depth);
    let sixteen = em.u32_const(16);
    let not_sixteen = em.cmp("!=", cfg.format.clone(), sixteen);
    let not_sixteen_paren = em.paren(not_sixteen);
    let depth_cond = em.logical("&&", depth_paren, not_sixteen_paren);
    em.if_start(depth_cond);
    let raw_depth = sample_copy(em, &cfg, at.clone(), "raw_depth");
    em.assign_var(&c, raw_depth);
    format_copy(em, &c, cfg.format.clone(), true, copy_rule);
    em.else_start();
    let rect_zw = em.swizzle(cfg.rect.clone(), "zw");
    let one = em.u32_const(1);
    let last_inner = em.sub(rect_zw, one);
    let last = em.paren(last_inner);
    let edge_mul = em.mul(last, cfg.scale.clone());
    let edge_rem = em.rem(at.clone(), cfg.scale.clone());
    let edge_init = em.add(edge_mul, edge_rem);
    let edge = em.declare_var("edge", t, Some(edge_init));
    em.if_start(cfg.wide.clone());
    let formats_w = em.component(cfg.formats.clone(), 'w');
    let one = em.u32_const(1);
    let w_minus_one = em.sub(formats_w, one);
    em.set_component(&edge, 'x', w_minus_one);
    em.end_if();
    let y_loop = UtilityLoop::begin(em, "y", cfg.step.clone());
    let x_loop = UtilityLoop::begin(em, "x", cfg.step.clone());
    let x_counter = em.load_var(&x_loop.counter);
    let y_counter = em.load_var(&y_loop.counter);
    let delta_parts = [x_counter, y_counter];
    let delta = em.vec_make(t, &delta_parts);
    let candidate_mul = em.mul(delta, cfg.scale.clone());
    let candidate_expr = em.add(at.clone(), candidate_mul);
    let candidate = em.let_value("candidate", candidate_expr);
    let candidate_x = em.component(candidate.clone(), 'x');
    let edge_for_x = em.load_var(&edge);
    let edge_x = em.component(edge_for_x, 'x');
    let tap_x = em.min(candidate_x, edge_x);
    let candidate_y = em.component(candidate, 'y');
    let edge_for_y = em.load_var(&edge);
    let edge_y = em.component(edge_for_y, 'y');
    let tap_y = em.copy_signed_min(candidate_y, edge_y);
    let tap_parts = [tap_x, tap_y];
    let tap_expr = em.vec_make(t, &tap_parts);
    let tap = em.let_value("tap", tap_expr);
    let filtered = filter_copy(em, &cfg, tap);
    let loaded_c = em.load_var(&c);
    let summed = em.add(loaded_c, filtered);
    em.assign_var(&c, summed);
    x_loop.end(em);
    y_loop.end(em);
    let loaded_c = em.load_var(&c);
    let step_sq_inner = em.mul(cfg.step.clone(), cfg.step.clone());
    let step_sq = em.paren(step_sq_inner);
    let averaged = em.div(loaded_c, step_sq);
    em.assign_var(&c, averaged);
    let full = em.f32_const(255.0);
    let gamma_flag = copy_flag(em, &cfg.control, 384);
    em.if_start(gamma_flag);
    let gamma_bits = em.component(cfg.weights.clone(), 'w');
    let gamma = em.gamma_bitcast(gamma_bits);
    let loaded_c = em.load_var(&c);
    let c_f = em.cast_to_f32(loaded_c);
    let normalized = em.div(c_f, full.clone());
    let gamma_vec = em.vec_splat(Kind::F32, 4, gamma);
    let corrected = em.utility_pow(normalized, gamma_vec);
    let corrected_scaled = em.mul(corrected, full.clone());
    let corrected_round = em.round(corrected_scaled);
    let corrected_u32 = em.float_to_u32(corrected_round);
    em.assign_var(&c, corrected_u32);
    em.end_if();
    let four = em.u32_const(4);
    let format_lt_four = em.cmp("<", cfg.format.clone(), four);
    let format_lt_four = em.paren(format_lt_four);
    let luma_flag = copy_flag(em, &cfg.control, 32768);
    let luma_flag = em.paren(luma_flag);
    let luma_cond = em.logical("&&", format_lt_four, luma_flag);
    em.if_start(luma_cond);
    let mut luma = em.u32_const(128);
    for (ch, w) in [('r', 66u32), ('g', 129), ('b', 25)] {
        let loaded_c = em.load_var(&c);
        let component = em.component(loaded_c, ch);
        let weight = em.u32_const(w);
        let term = em.mul(component, weight);
        luma = em.add(luma, term);
    }
    let luma_paren = em.paren(luma);
    let two_fifty_six = em.u32_const(256);
    let luma_div = em.div(luma_paren, two_fifty_six);
    let sixteen = em.u32_const(16);
    let luma_shift = em.add(luma_div, sixteen);
    em.set_component(&c, 'r', luma_shift);
    em.end_if();
    format_copy(em, &c, cfg.format.clone(), false, copy_rule);
    em.end_if();
    let loaded_c = em.load_var(&c);
    let c_f = em.cast_to_f32(loaded_c);
    let final_f = em.div(c_f, full);
    em.return_outputs(final_f, None);
}

pub(crate) fn utility_body<E: Emit + ?Sized>(em: &mut E, kind: Utility, input: &UtilityInputs) {
    match kind {
        Utility::Copy | Utility::CopyMs => utility_copy(em, kind, input),
        Utility::Fill | Utility::ColourFill => {
            let colour = input.params[0].clone();
            let depth = if kind == Utility::Fill {
                let y = em.component(input.params[1].clone(), 'x');
                Some(y)
            } else {
                None
            };
            em.return_outputs(colour, depth);
        }
        Utility::Overlay => {
            let sampled = em.utility_sample(0, input.uv.clone(), false);
            em.return_outputs(sampled, None);
        }
        Utility::DisplayNearest
        | Utility::DisplaySharp
        | Utility::DisplaySpatial
        | Utility::DisplaySpatialPrepared
        | Utility::DisplayEasu
        | Utility::DisplayRcas => crate::display::body(em, kind, input),
        Utility::DisplayFlat => crate::display::mark_flat_cells(em, input),
        Utility::Present | Utility::Weave => {
            let present = utility_present(em, kind, input);
            em.return_outputs(present, None);
        }
        Utility::Join => {
            let position_xy = em.swizzle(input.position.clone(), "xy");
            let xy_expr = em.float_to_u32(position_xy);
            let xy = em.let_value("xy", xy_expr);
            let y = em.component(xy.clone(), 'y');
            let scale = em.component(input.params[0].clone(), 'z');
            let line_expr = em.div(y.clone(), scale.clone());
            let line = em.let_value("line", line_expr);
            let within = em.rem(y, scale.clone());
            let split = em.component(input.params[0].clone(), 'w');
            let pixel = em.declare_var("pixel", ty(Kind::F32, 4), None);
            // The lines from `split` on come from the second image.
            let upper = em.cmp("<", line.clone(), split.clone());
            for (part, binding) in [(0, 0), (1, 2)] {
                let line = if part == 0 {
                    em.if_start(upper.clone());
                    line.clone()
                } else {
                    em.else_start();
                    let rest = em.sub(line.clone(), split.clone());
                    em.paren(rest)
                };
                let first = em.component(input.params[part].clone(), 'x');
                let step = em.component(input.params[part].clone(), 'y');
                let steps = em.mul(line, step);
                let row = em.add(first, steps);
                let row = em.paren(row);
                let row = em.mul(row, scale.clone());
                let source = em.add(row, within.clone());
                let x = em.component(xy.clone(), 'x');
                let at = em.vec_make(ty(Kind::U32, 2), &[x, source]);
                let loaded = em.utility_load(binding, at, None);
                em.assign_var(&pixel, loaded);
            }
            em.end_if();
            let loaded = em.load_var(&pixel);
            em.return_outputs(loaded, None);
        }
        Utility::Crop | Utility::Field => {
            let position_xy = em.swizzle(input.position.clone(), "xy");
            let xy_expr = em.float_to_u32(position_xy);
            let xy = em.let_value("xy", xy_expr);
            let first = em.component(input.params[0].clone(), 'x');
            let at = if kind == Utility::Crop {
                let scaled = em.mul(xy, first.clone());
                let two = em.u32_const(2);
                let half = em.div(first, two);
                let half_vec = em.vec_splat(Kind::U32, 2, half);
                em.add(scaled, half_vec)
            } else {
                let y = em.component(xy.clone(), 'y');
                let step = em.component(input.params[0].clone(), 'y');
                let scale = em.component(input.params[0].clone(), 'z');
                let y_scaled = em.div(y.clone(), scale.clone());
                let row_step = em.mul(y_scaled, step);
                let row = em.add(first, row_step);
                let row_paren = em.paren(row);
                let row_scale = em.mul(row_paren, scale.clone());
                let y_rem = em.rem(y, scale);
                let source = em.add(row_scale, y_rem);
                let x = em.component(xy, 'x');
                let parts = [x, source];
                em.vec_make(ty(Kind::U32, 2), &parts)
            };
            let loaded = em.utility_load(0, at, None);
            em.return_outputs(loaded, None);
        }
    }
}

pub(crate) fn utility_vertex<E: Emit + ?Sized>(em: &mut E, index: Val, uv: bool) {
    // The oversized triangle covers the viewport, with v increasing down the image.
    let minus_one = em.f32_const(-1.0);
    let three = em.f32_const(3.0);
    let one = em.u32_const(1);
    let is_x = em.cmp("==", index.clone(), one);
    let x = em.select(minus_one.clone(), three.clone(), is_x);
    let two = em.u32_const(2);
    let is_y = em.cmp("==", index, two);
    let y = em.select(minus_one, three, is_y);
    let xy_make = em.vec_make(ty(Kind::F32, 2), &[x, y]);
    let xy = em.let_value("xy", xy_make);
    let zero = em.f32_const(0.0);
    let one_f = em.f32_const(1.0);
    let position = em.vec_make(ty(Kind::F32, 4), &[xy.clone(), zero, one_f]);
    if uv {
        let half = em.f32_const(0.5);
        let neg_half = em.f32_const(-0.5);
        let scale = em.vec_make(ty(Kind::F32, 2), &[half.clone(), neg_half]);
        let scaled = em.mul(xy, scale);
        let half_vec = em.vec_splat(Kind::F32, 2, half);
        let coord = em.add(scaled, half_vec);
        em.utility_vertex_output(position, Some(coord));
    } else {
        em.utility_vertex_output(position, None);
    }
}

pub(crate) fn utility_text(dialect: TextDialect, kind: Utility) -> String {
    let mut em = TextEmitter::new(dialect, 0);
    let wgsl = dialect == TextDialect::Wgsl;
    let uv = kind.uses_uv();
    if !wgsl {
        em.push_raw("#include <metal_stdlib>\nusing namespace metal;\n");
    }
    if uv {
        if wgsl {
            em.push_raw("struct Vertex { @builtin(position) position: vec4<f32>, @location(0) uv: vec2<f32>, }\n");
        } else {
            em.push_raw("struct Vertex { float4 position [[position]]; float2 uv [[center_perspective, user(locn0)]]; };\n");
        }
    }
    if wgsl {
        em.push_raw(&format!(
            "@vertex fn vertex(@builtin(vertex_index) i: u32) -> {} {{\n",
            if uv {
                "Vertex"
            } else {
                "@builtin(position) vec4<f32>"
            }
        ));
    } else {
        em.push_raw(&format!(
            "vertex {} vs_main(uint i [[vertex_id]]) {{\n",
            if uv { "Vertex" } else { "float4" }
        ));
    }
    em.set_indent(4);
    let index = Val::text(ty(Kind::U32, 1), "i".into());
    utility_vertex(&mut em, index, uv);
    em.set_indent(0);
    em.push_raw("}\n");
    let mut input = UtilityInputs::default();
    if kind.is_copy() {
        input.overrides = CopyOverrides::declare(&mut em);
    }
    if !wgsl && kind.is_copy() {
        em.push_raw("static uint shr(uint x,uint n){return x >> n;}\nstatic uint shl(uint x,uint n){return x << n;}\n");
    }
    if !wgsl && kind == Utility::DisplayEasu {
        em.push_raw("static uint shr(uint x,uint n){return x >> n;}\n");
    }
    if uv && !kind.is_display() {
        input.srgb = em.utility_constant(0, "srgb", UtilityDefault::Bool(false));
        input.has_srgb = true;
    }
    if kind == Utility::Fill {
        if wgsl {
            em.push_raw("struct FragmentOut { @location(0) colour: vec4<f32>, @builtin(frag_depth) depth: f32, }\n");
        } else {
            em.push_raw(
                "struct FragmentOut { float4 colour [[color(0)]]; float depth [[depth(any)]]; };\n",
            );
        }
    }
    if kind.uniform_count() > 0 {
        em.push_raw("struct Params {\n");
        for i in 0..kind.uniform_count() {
            let t = em.type_name(kind.uniform_type());
            if wgsl {
                em.push_raw(&format!("    v{i}: {t},\n"));
            } else {
                em.push_raw(&format!("    {t} v{i};\n"));
            }
            input.params[i as usize] = Val::text(kind.uniform_type(), format!("p.v{i}"));
        }
        em.push_raw(if wgsl { "}\n" } else { "};\n" });
        if wgsl {
            em.push_raw(&format!(
                "@group(0) @binding({}) var<uniform> p: Params;\n",
                kind.uniform_binding()
            ));
        }
    }
    let has_image = !matches!(kind, Utility::Fill | Utility::ColourFill);
    if wgsl {
        if has_image {
            em.push_raw(&format!(
                "@group(0) @binding(0) var image0: {}<f32>;\n",
                if kind == Utility::CopyMs {
                    "texture_multisampled_2d"
                } else {
                    "texture_2d"
                }
            ));
        }
        if kind.is_copy() {
            em.push_raw("@group(0) @binding(1) var image1: texture_depth_2d;\n");
        }
        if uv {
            em.push_raw("@group(0) @binding(1) var image_sampler: sampler;\n");
        }
        if matches!(kind, Utility::Weave | Utility::Join) {
            em.push_raw("@group(0) @binding(2) var image2: texture_2d<f32>;\n");
        }
        em.push_raw(&format!(
            "@fragment fn fragment({}) -> {} {{\n",
            if uv {
                "in: Vertex"
            } else {
                "@builtin(position) position: vec4<f32>"
            },
            if kind == Utility::Fill {
                "FragmentOut"
            } else {
                "@location(0) vec4<f32>"
            }
        ));
    } else {
        em.push_raw(&format!(
            "fragment {} fs_main({}",
            if kind == Utility::Fill {
                "FragmentOut"
            } else {
                "float4"
            },
            if uv {
                "Vertex in [[stage_in]]"
            } else {
                "float4 position [[position]]"
            }
        ));
        if kind.uniform_count() > 0 {
            em.push_raw(&format!(
                ", constant Params& p [[buffer({})]]",
                kind.uniform_binding()
            ));
        }
        if has_image {
            em.push_raw(&format!(
                ", {} image0 [[texture(16)]]",
                if uv {
                    "texture2d<float>"
                } else if kind == Utility::CopyMs {
                    "texture2d_ms<float>"
                } else {
                    "texture2d<float, access::read>"
                }
            ));
        }
        if kind.is_copy() {
            em.push_raw(", depth2d<float, access::read> image1 [[texture(0)]]");
        }
        if uv {
            em.push_raw(", sampler image_sampler [[sampler(9)]]");
        }
        if kind == Utility::Weave {
            em.push_raw(", texture2d<float> image2 [[texture(1)]]");
        }
        if kind == Utility::Join {
            em.push_raw(", texture2d<float, access::read> image2 [[texture(1)]]");
        }
        em.push_raw(") {\n");
    }
    input.position = Val::text(ty(Kind::F32, 4), "position".into());
    input.uv = Val::text(ty(Kind::F32, 2), "in.uv".into());
    em.set_indent(4);
    utility_body(&mut em, kind, &input);
    em.push_raw("}\n");
    em.finish()
}

pub fn utility_wgsl(kind: Utility) -> String {
    utility_text(TextDialect::Wgsl, kind)
}

pub fn utility_msl(kind: Utility) -> String {
    utility_text(TextDialect::Msl, kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WebGPU copies with a shader of its own. It must have a case for every format that the
    /// shared rules change, for depth and for colour.
    #[test]
    fn the_webgpu_copy_shader_knows_every_copy_format() {
        let source = include_str!("../../gpu/src/copy.wgsl");
        let (_, body) = source
            .split_once("fn fragment(")
            .expect("the fragment stage");
        let (depth, colour) = body.split_once("} else {").expect("the colour branch");
        for (is_depth, text) in [(true, depth), (false, colour)] {
            let cases: Vec<u32> = text
                .lines()
                .filter_map(|line| line.trim().strip_prefix("case ")?.split_once(':'))
                .flat_map(|(ids, _)| ids.split(','))
                .map(|id| {
                    id.trim()
                        .trim_end_matches('u')
                        .parse()
                        .expect("a format number")
                })
                .collect();
            for format in 0..=12 {
                assert_eq!(
                    cases.contains(&format),
                    copy_rule(is_depth, format) != CopyRule::Rgba,
                    "format {format}, depth {is_depth}"
                );
            }
        }
    }
}
