//! Final-picture filters shared by Metal, Vulkan and WebGPU.

use crate::emit::{Emit, Kind, Val, ty};
use crate::utility::{Utility, UtilityInputs, UtilityLoop};

// The text emitter normally relies on the caller to preserve operator precedence.
macro_rules! arithmetic {
    ($($name:ident),*) => {
        $(pub(crate) fn $name(em: &mut (impl Emit + ?Sized), a: Val, b: Val) -> Val {
            let value = em.$name(a, b);
            em.paren(value)
        })*
    }
}

arithmetic!(add, sub, mul, div);

pub(crate) fn splat(em: &mut (impl Emit + ?Sized), width: u8, x: f32) -> Val {
    let value = em.f32_const(x);
    em.vec_splat(Kind::F32, width, value)
}

fn magnitude(em: &mut (impl Emit + ?Sized), value: Val) -> Val {
    let zero = em.f32_const(0.0);
    let negated = sub(em, zero, value.clone());
    em.max(negated, value)
}

fn lerp(em: &mut (impl Emit + ?Sized), a: Val, b: Val, weight: Val) -> Val {
    let difference = sub(em, b, a.clone());
    let offset = mul(em, difference, weight);
    add(em, a, offset)
}

fn rgb_sample(em: &mut (impl Emit + ?Sized), uv: Val) -> Val {
    let colour = em.utility_sample(0, uv, true);
    em.swizzle(colour, "rgb")
}

fn load(em: &mut (impl Emit + ?Sized), texel: Val) -> Val {
    let at = em.float_to_u32(texel);
    em.utility_load(0, at, None)
}

pub(crate) fn rgb_load(em: &mut (impl Emit + ?Sized), texel: Val) -> Val {
    let colour = load(em, texel);
    em.swizzle(colour, "rgb")
}

pub(crate) fn cell_texel(
    em: &mut (impl Emit + ?Sized),
    base: Val,
    last: Val,
    [x, y]: [f32; 2],
) -> Val {
    let x = em.f32_const(x);
    let y = em.f32_const(y);
    let offset = em.vec_make(ty(Kind::F32, 2), &[x, y]);
    let texel = add(em, base, offset);
    let zero = splat(em, 2, 0.0);
    em.clamp(texel, zero, last)
}

pub(crate) fn cell_range(em: &mut (impl Emit + ?Sized), [a, b, c, d]: [Val; 4]) -> (Val, Val) {
    let low1 = em.min(a.clone(), b.clone());
    let low2 = em.min(c.clone(), d.clone());
    let low = em.min(low1, low2);
    let high1 = em.max(a, b);
    let high2 = em.max(c, d);
    let high = em.max(high1, high2);
    (low, high)
}

/// Marks forward 2×2 cells whose four RGB samples agree. A texture read of the marked
/// upper-left corner then suffices for every output pixel in that source cell.
pub(crate) fn mark_flat_cells(em: &mut (impl Emit + ?Sized), input: &UtilityInputs) {
    let size = em.utility_dimensions(0, false);
    let size = em.cast_to_f32(size);
    let one = splat(em, 2, 1.0);
    let last = sub(em, size, one);
    let last = em.let_value("last_texel", last);
    let at = em.swizzle(input.position.clone(), "xy");
    let at = em.floor(at);
    let at = em.let_value("texel", at);
    let pixels = [
        ("a", [0.0, 0.0]),
        ("b", [1.0, 0.0]),
        ("c", [0.0, 1.0]),
        ("d", [1.0, 1.0]),
    ]
    .map(|(name, offset)| {
        let texel = cell_texel(em, at.clone(), last.clone(), offset);
        let rgb = rgb_load(em, texel);
        em.let_value(name, rgb)
    });
    let rgb = pixels[0].clone();
    let (low, high) = cell_range(em, pixels);
    let range = sub(em, high, low);
    let weights = splat(em, 3, 1.0);
    let difference = em.dot(range, weights);
    let zero = em.f32_const(0.0);
    let flat = em.cmp("==", difference, zero.clone());
    let one = em.f32_const(1.0);
    let flag = em.select(zero, one, flat);
    let rgba = em.vec_make(ty(Kind::F32, 4), &[rgb, flag]);
    em.return_outputs(rgba, None);
}

pub(crate) fn finish(em: &mut (impl Emit + ?Sized), rgb: Val) {
    let alpha = em.f32_const(1.0);
    let rgba = em.vec_make(ty(Kind::F32, 4), &[rgb, alpha]);
    em.return_outputs(rgba, None);
}

pub(crate) fn body(em: &mut (impl Emit + ?Sized), kind: Utility, input: &UtilityInputs) {
    let dimensions = em.utility_dimensions(0, false);
    let dims = em.cast_to_f32(dimensions.clone());
    let size = em.let_value("source_size", dims);
    let target = em.swizzle(input.params[0].clone(), "xy");
    let target = em.let_value("target_size", target);

    // Recover the integer raster index from the interpolant. Compute the mapped centre
    // from that index, so a nearest tie never depends on interpolation error.
    let spatial_filter = matches!(
        kind,
        Utility::DisplaySpatial | Utility::DisplaySpatialPrepared
    );
    let raster = if spatial_filter {
        None
    } else {
        let raster = mul(em, input.uv.clone(), target.clone());
        let raster = em.floor(raster);
        Some(em.let_value("raster", raster))
    };
    if kind == Utility::DisplayNearest {
        let raster = raster.expect("nearest uses the integer raster coordinate");
        let integer = em.float_to_u32(raster);
        let target = em.float_to_u32(target);
        let one = em.u32_const(1);
        let one = em.vec_splat(Kind::U32, 2, one);
        let two = em.u32_const(2);
        let twice = em.vec_splat(Kind::U32, 2, two);
        let twice_at = mul(em, integer, twice.clone());
        let centre = add(em, twice_at, one);
        let numerator = mul(em, centre, dimensions);
        let numerator = em.let_value("numerator", numerator);
        let denominator = mul(em, target, twice);
        let denominator = em.let_value("denominator", denominator);
        // The integer quotient without an integer divide, which some GPUs (V3D) expand to
        // a long sequence: a float estimate is within one of it, then exact products fix it.
        let n = em.cast_to_f32(numerator.clone());
        let d = em.cast_to_f32(denominator.clone());
        let estimate = div(em, n, d);
        let estimate = em.floor(estimate);
        let estimate = em.float_to_u32(estimate);
        let estimate = em.let_value("estimate", estimate);
        let one_u = em.u32_const(1);
        let one_u = em.vec_splat(Kind::U32, 2, one_u);
        let next = add(em, estimate.clone(), one_u.clone());
        let next = em.let_value("next", next);
        let next_product = mul(em, next.clone(), denominator.clone());
        let low = em.cmp("<=", next_product, numerator.clone());
        let estimate = em.select(estimate, next, low);
        let estimate = em.let_value("raised", estimate);
        let product = mul(em, estimate.clone(), denominator);
        let high = em.cmp(">", product, numerator);
        let previous = sub(em, estimate.clone(), one_u);
        let texel = em.select(estimate, previous, high);
        let texel = em.cast_to_f32(texel);
        let half = splat(em, 2, 0.5);
        let centre = add(em, texel, half);
        let uv = div(em, centre, size);
        let rgb = rgb_sample(em, uv);
        finish(em, rgb);
        return;
    }
    if kind == Utility::DisplayRcas {
        let raster = raster.expect("RCAS uses the integer raster coordinate");
        let sharpness = em.component(input.params[0].clone(), 'z');
        crate::fsr1::rcas(em, raster, size, sharpness);
        return;
    }
    let half = splat(em, 2, 0.5);
    let mapped = if let Some(raster) = raster {
        let centre = add(em, raster, half.clone());
        let numerator = mul(em, centre, size.clone());
        div(em, numerator, target.clone())
    } else {
        mul(em, input.uv.clone(), size.clone())
    };
    let mapped = em.let_value("mapped", mapped);
    if kind == Utility::DisplayEasu {
        crate::fsr1::easu(em, mapped, size);
        return;
    }
    let footprint = div(em, size.clone(), target);
    let footprint = em.let_value("footprint", footprint);
    let fx = em.component(footprint.clone(), 'x');
    let fy = em.component(footprint.clone(), 'y');
    let one = em.f32_const(1.0);
    let reduce_x = em.cmp(">", fx, one.clone());
    let reduce_y = em.cmp(">", fy, one);
    let reduced = em.logical("||", reduce_x, reduce_y);

    let rgb = em.declare_var("picture_rgb", ty(Kind::F32, 3), None);
    em.if_start(reduced);
    let down = if kind == Utility::DisplaySharp {
        area(em, mapped.clone(), footprint.clone())
    } else {
        let uv = div(em, mapped.clone(), size.clone());
        rgb_sample(em, uv)
    };
    em.assign_var(&rgb, down);
    em.else_start();
    let up = if kind == Utility::DisplaySharp {
        // The boundary is the nearest integer in edge coordinates. The weight on
        // its right is the portion of this output pixel to the right of that boundary.
        let right = add(em, mapped.clone(), half.clone());
        let boundary = em.floor(right);
        let offset = sub(em, mapped, boundary.clone());
        let offset = div(em, offset, footprint);
        let weight = add(em, offset, half.clone());
        let zero = splat(em, 2, 0.0);
        let one = splat(em, 2, 1.0);
        let weight = em.clamp(weight, zero, one);
        let left = sub(em, boundary, half);
        let sample = add(em, left, weight);
        let uv = div(em, sample, size);
        rgb_sample(em, uv)
    } else {
        let strength = em.component(input.params[0].clone(), 'z');
        spatial(
            em,
            mapped,
            size,
            footprint,
            strength,
            kind == Utility::DisplaySpatialPrepared,
        )
    };
    em.assign_var(&rgb, up);
    em.end_if();
    let result = em.load_var(&rgb);
    finish(em, result);
}

fn area(em: &mut (impl Emit + ?Sized), mapped: Val, footprint: Val) -> Val {
    // The reduction footprint can cover arbitrarily many source texels. Sum the
    // overlap of each covered texel along each axis, including a mixed-scale axis.
    let half = em.f32_const(0.5);
    let radius = mul(em, footprint.clone(), half);
    let zero = splat(em, 2, 0.0);
    let lo = sub(em, mapped.clone(), radius.clone());
    let lo = em.max(lo, zero);
    let lo = em.let_value("area_lo", lo);
    let hi = add(em, mapped, radius);
    let hi = em.let_value("area_hi", hi);
    let first = em.floor(lo.clone());
    let first = em.let_value("area_first", first);
    let size = em.utility_dimensions(0, false);
    let size = em.cast_to_f32(size);
    let hi = em.min(hi, size);
    let one = splat(em, 2, 1.0);
    let coverage = sub(em, hi.clone(), first.clone());
    let zero = splat(em, 2, 0.0);
    let negative = sub(em, zero.clone(), coverage); // ceil(x) = -floor(-x)
    let floor = em.floor(negative);
    let counts = sub(em, zero, floor);
    let counts = em.let_value("area_counts", counts);
    let count_x = em.component(counts.clone(), 'x');
    let count_x = em.float_to_u32(count_x);
    let count_y = em.component(counts, 'y');
    let count_y = em.float_to_u32(count_y);

    let zero = splat(em, 3, 0.0);
    let sum = em.declare_var("area_sum", ty(Kind::F32, 3), Some(zero));
    let rows = UtilityLoop::begin(em, "row", count_y);
    let row = em.load_var(&rows.counter);
    let row = em.cast_to_f32(row);
    let cols = UtilityLoop::begin(em, "col", count_x);
    let col = em.load_var(&cols.counter);
    let col = em.cast_to_f32(col);
    let offset = em.vec_make(ty(Kind::F32, 2), &[col, row]);
    let at = add(em, first, offset);
    let at = em.let_value("area_texel", at);
    let end = add(em, at.clone(), one);
    let end = em.min(hi, end);
    let start = em.max(lo, at.clone());
    let covered = sub(em, end, start);
    let weights = div(em, covered, footprint);
    let x = em.component(weights.clone(), 'x');
    let y = em.component(weights, 'y');
    let weight = mul(em, x, y);
    let texel = rgb_load(em, at);
    let weighted = mul(em, texel, weight);
    let old = em.load_var(&sum);
    let total = add(em, old, weighted);
    em.assign_var(&sum, total);
    cols.end(em);
    rows.end(em);
    em.load_var(&sum)
}

fn spatial(
    em: &mut (impl Emit + ?Sized),
    mapped: Val,
    size: Val,
    footprint: Val,
    sharpness: Val,
    prepared: bool,
) -> Val {
    let half = splat(em, 2, 0.5);
    let position = sub(em, mapped.clone(), half);
    let base = em.floor(position.clone());
    let base = em.let_value("base", base);
    let frac = sub(em, position, base.clone());
    let frac = em.let_value("phase", frac);
    let one = splat(em, 2, 1.0);
    let last = sub(em, size.clone(), one);
    let last = em.let_value("last_texel", last);
    let texel = cell_texel(em, base.clone(), last.clone(), [0.0, 0.0]);
    let first = load(em, texel);
    let first = em.let_value("first_texel", first);
    let colour = em.swizzle(first.clone(), "rgb");
    let a = em.let_value("a", colour);
    if prepared {
        let flag = em.component(first, 'a');
        let zero = em.f32_const(0.0);
        let flat = em.cmp(">", flag, zero);
        em.if_start(flat);
        finish(em, a.clone());
        em.end_if();
    }
    let [b, c, d] =
        [("b", [1.0, 0.0]), ("c", [0.0, 1.0]), ("d", [1.0, 1.0])].map(|(name, offset)| {
            let texel = cell_texel(em, base.clone(), last.clone(), offset);
            let rgb = rgb_load(em, texel);
            em.let_value(name, rgb)
        });
    let coefficients = [0.2126, 0.7152, 0.0722].map(|v| em.f32_const(v));
    let luma = em.vec_make(ty(Kind::F32, 3), &coefficients);
    let (low, high) = cell_range(em, [a.clone(), b.clone(), c.clone(), d.clone()]);
    let low = em.let_value("local_min", low);
    let high = em.let_value("local_max", high);
    let range = sub(em, high.clone(), low.clone());
    let contrast = em.dot(range, luma.clone());
    let contrast = em.let_value("local_contrast", contrast);

    if !prepared {
        let zero = em.f32_const(0.0);
        let flat = em.cmp("==", contrast.clone(), zero);
        em.if_start(flat);
        finish(em, a.clone());
        em.end_if();
    }

    let x = em.component(frac.clone(), 'x');
    let y = em.component(frac, 'y');
    let top = lerp(em, a.clone(), b.clone(), x.clone());
    let bottom = lerp(em, c.clone(), d.clone(), x.clone());
    let bilinear = lerp(em, top, bottom, y.clone());
    let bilinear = em.let_value("bilinear", bilinear);

    // A quad has two possible triangulations. Favor the one connecting the closer
    // luminances, which preserves continuity along an oblique edge. The triangulations
    // and bilinear all agree along the cell sides. Blend the correction in according to
    // diagonal contrast so ambiguous directions (including axis-aligned steps) stay linear.
    let ad = sub(em, d.clone(), a.clone());
    let bc = sub(em, b.clone(), c.clone());
    let ad_luma = em.dot(ad, luma.clone());
    let bc_luma = em.dot(bc, luma.clone());
    let ad = magnitude(em, ad_luma);
    let bc = magnitude(em, bc_luma);
    let delta = sub(em, bc, ad);
    let delta = em.let_value("diagonal_difference", delta);
    let zero = em.f32_const(0.0);
    let one = em.f32_const(1.0);
    let use_ad = em.cmp(">", delta.clone(), zero.clone());
    let ad_xy = em.min(x.clone(), y.clone());
    let xy = add(em, x.clone(), y.clone());
    let bc_xy = sub(em, xy, one.clone());
    let bc_xy = em.max(bc_xy, zero.clone());
    let triangle_xy = em.select(bc_xy, ad_xy, use_ad);
    let xy = mul(em, x, y);
    let correction = sub(em, triangle_xy, xy);
    let diagonal_contrast = magnitude(em, delta);
    let factor = em.f32_const(0.5);
    let confidence = mul(em, diagonal_contrast, factor);
    let weight = mul(em, correction, confidence);
    let left = sub(em, a.clone(), c.clone());
    let right = sub(em, d.clone(), b.clone());
    let cross = add(em, left, right);
    let offset = mul(em, cross, weight);
    let reconstructed = add(em, bilinear, offset);
    let reconstructed = em.let_value("reconstructed", reconstructed);

    // At a hard edge, the reconstructed ramp estimates where the edge crosses the
    // source cell. Convert that ramp to a narrower estimate of output-pixel coverage.
    // Leave slowly changing colours linear, and keep each channel inside the cell range.
    let knee = em.f32_const(96.0 / 255.0);
    let excess = sub(em, contrast.clone(), knee.clone());
    let excess = div(em, excess, knee);
    let edge = em.clamp(excess, zero.clone(), one.clone());
    let gain = em.f32_const(0.9);
    let edge_gain = mul(em, edge, gain);
    let middle = add(em, low.clone(), high.clone());
    let half = em.f32_const(0.5);
    let middle = mul(em, middle, half);
    let offset = sub(em, reconstructed.clone(), middle);
    let offset = mul(em, offset, edge_gain);
    let coverage = add(em, reconstructed, offset);
    let coverage = em.clamp(coverage, low.clone(), high.clone());
    let coverage = em.let_value("coverage", coverage);
    let out = em.declare_var("spatial_rgb", ty(Kind::F32, 3), Some(coverage.clone()));

    let sharpen = em.cmp(">", sharpness.clone(), zero.clone());
    em.if_start(sharpen);
    let attenuation_scale = em.f32_const(3.0);
    let attenuation = mul(em, contrast.clone(), attenuation_scale);
    let gain = sub(em, one.clone(), attenuation);
    let gain = em.clamp(gain, zero.clone(), one);
    let gain = mul(em, gain, sharpness);
    let positive = em.cmp(">", gain.clone(), zero.clone());
    let detail_present = em.cmp(">", contrast, zero.clone());
    let active = em.logical("&&", positive, detail_present);
    em.if_start(active);
    // Estimate contrast around the reconstructed output centre along the dominant
    // gradient. The radius is measured in output pixels, with a source-space floor
    // so that ramps several texels wide still get sharpened at high enlargement.
    let gx1 = sub(em, b.clone(), a.clone());
    let gx2 = sub(em, d.clone(), c.clone());
    let gx = add(em, gx1, gx2);
    let gx = em.dot(gx, luma.clone());
    let gy1 = sub(em, c, a);
    let gy2 = sub(em, d, b);
    let gy = add(em, gy1, gy2);
    let gy = em.dot(gy, luma);
    let gx = magnitude(em, gx);
    let gy = magnitude(em, gy);
    let horizontal = em.cmp(">=", gx, gy);
    let two = em.f32_const(2.0);
    let radius = mul(em, footprint, two);
    let floor = splat(em, 2, 1.75);
    let radius = em.max(radius, floor);
    let rx = em.component(radius.clone(), 'x');
    let ry = em.component(radius, 'y');
    let dx = em.select(zero.clone(), rx, horizontal.clone());
    let dy = em.select(ry, zero, horizontal);
    let shift = em.vec_make(ty(Kind::F32, 2), &[dx, dy]);
    let before = sub(em, mapped.clone(), shift.clone());
    let before = div(em, before, size.clone());
    let after = add(em, mapped, shift);
    let after = div(em, after, size);
    let before = rgb_sample(em, before);
    let after = rgb_sample(em, after);
    let neighbors = add(em, before, after);
    let half = em.f32_const(0.5);
    let mean = mul(em, neighbors, half);
    let detail = sub(em, coverage.clone(), mean);
    let boosted = mul(em, detail, gain);
    let sharpened = add(em, coverage, boosted);
    let limited = em.clamp(sharpened, low, high);
    em.assign_var(&out, limited);
    em.end_if();
    em.end_if();
    em.load_var(&out)
}
