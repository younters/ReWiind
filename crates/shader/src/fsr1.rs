//! AMD FidelityFX Super Resolution 1.0, the Spatial display filter on Vulkan (spec 04c
//! section 5): EASU enlarges the picture, RCAS then sharpens it at the output size.
//!
//! Ported from the 32-bit path of `ffx_fsr1.h` v1.20210629
//! (github.com/GPUOpen-Effects/FidelityFX-FSR, commit a21ffb8f6c13233ba336352bdff293894c706575).
//! The arithmetic is AMD's, arranged over vectors of four taps so that each gathered channel
//! is weighted by one dot product.
//!
//! Copyright (c) 2021 Advanced Micro Devices, Inc. All rights reserved.
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy
//! of this software and associated documentation files (the "Software"), to deal
//! in the Software without restriction, including without limitation the rights
//! to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
//! copies of the Software, and to permit persons to whom the Software is
//! furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in
//! all copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL THE
//! AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
//! THE SOFTWARE.

use crate::display::{add, cell_range, cell_texel, div, finish, mul, rgb_load, splat, sub};
use crate::emit::{Emit, Kind, Val, ty};

fn vec4(em: &mut (impl Emit + ?Sized), parts: [&Val; 4]) -> Val {
    em.vec_make(ty(Kind::F32, 4), &parts.map(Clone::clone))
}

/// AMD's reciprocal estimate (`APrxLoRcpF1`), finite for every input.
fn approximate_reciprocal(em: &mut (impl Emit + ?Sized), value: Val) -> Val {
    let width = value.ty.width;
    let bits = em.u32_const(0x7ef0_7ebb);
    let bits = if width == 1 {
        bits
    } else {
        em.vec_splat(Kind::U32, width, bits)
    };
    let value = em.float_bits(value);
    let bits = sub(em, bits, value);
    em.gamma_bitcast(bits)
}

/// The three channels of the 2×2 texels around `fp + offset`, in gather order: bottom left,
/// bottom right, top right, top left.
fn gather(
    em: &mut (impl Emit + ?Sized),
    fp: &Val,
    size: &Val,
    [x, y]: [f32; 2],
    names: [&str; 3],
) -> [Val; 3] {
    let x = em.f32_const(x);
    let y = em.f32_const(y);
    let offset = em.vec_make(ty(Kind::F32, 2), &[x, y]);
    let corner = add(em, fp.clone(), offset);
    let uv = div(em, corner, size.clone());
    let uv = em.let_value(&format!("{}_uv", names[0]), uv);
    let mut channel = 0;
    names.map(|name| {
        let texels = em.utility_gather(0, uv.clone(), channel);
        channel += 1;
        em.let_value(name, texels)
    })
}

/// Twice the approximate luminance of four gathered texels.
fn luma(em: &mut (impl Emit + ?Sized), [r, g, b]: &[Val; 3], name: &str) -> Val {
    let half = em.f32_const(0.5);
    let r = mul(em, r.clone(), half.clone());
    let b = mul(em, b.clone(), half);
    let sum = add(em, r, g.clone());
    let sum = add(em, sum, b);
    em.let_value(name, sum)
}

/// Edge-adaptive spatial upsampling: a 12-tap kernel stretched along the local edge, limited
/// to the range of the four nearest texels. `mapped` is the output pixel's centre in texels.
///
/// ```text
///     b c
///   e f g h
///   i j k l
///     n o
/// ```
pub(crate) fn easu(em: &mut (impl Emit + ?Sized), mapped: Val, size: Val) {
    let half = splat(em, 2, 0.5);
    let position = sub(em, mapped, half);
    let position = em.let_value("position_f", position);
    let fp = em.floor(position.clone());
    let fp = em.let_value("fp", fp);
    let pp = sub(em, position, fp.clone());
    let pp = em.let_value("pp", pp);

    let ijfe = gather(em, &fp, &size, [0.0, 1.0], ["ijfe_r", "ijfe_g", "ijfe_b"]);
    let klhg = gather(em, &fp, &size, [2.0, 1.0], ["klhg_r", "klhg_g", "klhg_b"]);
    let mut texel = |from: &[Val; 3], letter: char, name: &str| {
        let parts = [0, 1, 2].map(|i| em.component(from[i].clone(), letter));
        let rgb = em.vec_make(ty(Kind::F32, 3), &parts);
        em.let_value(name, rgb)
    };
    let nearest = [
        texel(&ijfe, 'z', "f"),
        texel(&klhg, 'w', "g"),
        texel(&ijfe, 'y', "j"),
        texel(&klhg, 'x', "k"),
    ];
    let (low, high) = cell_range(em, nearest);
    let low = em.let_value("low", low);
    let high = em.let_value("high", high);
    // The result is limited to this range, so where it is empty the answer is known.
    let range = sub(em, high.clone(), low.clone());
    let ones = splat(em, 3, 1.0);
    let range = em.dot(range, ones);
    let zero = em.f32_const(0.0);
    let flat = em.cmp("<=", range, zero.clone());
    em.if_start(flat);
    finish(em, low.clone());
    em.end_if();

    let bczz = gather(em, &fp, &size, [1.0, -1.0], ["bczz_r", "bczz_g", "bczz_b"]);
    let zzon = gather(em, &fp, &size, [1.0, 3.0], ["zzon_r", "zzon_g", "zzon_b"]);
    let ijfe_l = luma(em, &ijfe, "ijfe_l");
    let klhg_l = luma(em, &klhg, "klhg_l");
    let bczz_l = luma(em, &bczz, "bczz_l");
    let zzon_l = luma(em, &zzon, "zzon_l");
    let [b, c] = ['x', 'y'].map(|letter| em.component(bczz_l.clone(), letter));
    let [i, j, f, e] = ['x', 'y', 'z', 'w'].map(|letter| em.component(ijfe_l.clone(), letter));
    let [k, l, h, g] = ['x', 'y', 'z', 'w'].map(|letter| em.component(klhg_l.clone(), letter));
    let [o, n] = ['z', 'w'].map(|letter| em.component(zzon_l.clone(), letter));

    // The '+' of luminances around each of f, g, j and k, weighted bilinearly.
    let x = em.component(pp.clone(), 'x');
    let y = em.component(pp.clone(), 'y');
    let one = em.f32_const(1.0);
    let rx = sub(em, one.clone(), x.clone());
    let ry = sub(em, one.clone(), y.clone());
    let near = [
        mul(em, rx.clone(), ry.clone()),
        mul(em, x.clone(), ry),
        mul(em, rx, y.clone()),
        mul(em, x.clone(), y.clone()),
    ];
    let near = vec4(em, near.each_ref());
    let near = em.let_value("near", near);
    let centre = vec4(em, [&f, &g, &j, &k]);
    let centre = em.let_value("centre", centre);
    let mut axis = |before: [&Val; 4], after: [&Val; 4], name: &str| {
        let before = vec4(em, before);
        let before = em.let_value(&format!("{name}_before"), before);
        let after = vec4(em, after);
        let after = em.let_value(&format!("{name}_after"), after);
        let forward = sub(em, after.clone(), centre.clone());
        let forward = em.abs(forward);
        let backward = sub(em, centre.clone(), before.clone());
        let backward = em.abs(backward);
        let steepest = em.max(forward, backward);
        let slope = sub(em, after, before);
        let slope = em.let_value(&format!("{name}_slope"), slope);
        // 0 where the gradient reverses, up to 1 where it runs on.
        let inverse = approximate_reciprocal(em, steepest);
        let size = em.abs(slope.clone());
        let run = mul(em, size, inverse);
        let zeros = splat(em, 4, 0.0);
        let ones = splat(em, 4, 1.0);
        let run = em.clamp(run, zeros, ones);
        let run = em.let_value(&format!("{name}_run"), run);
        let run = mul(em, run.clone(), run);
        let direction = em.dot(slope, near.clone());
        let direction = em.let_value(&format!("{name}_direction"), direction);
        (direction, run)
    };
    let (dx, run_x) = axis([&e, &f, &i, &j], [&g, &h, &k, &l], "across");
    let (dy, run_y) = axis([&b, &c, &f, &g], [&j, &k, &n, &o], "down");
    let runs = add(em, run_x, run_y);
    let length = em.dot(runs, near);
    let half = em.f32_const(0.5);
    let length = mul(em, length, half.clone());
    let length = em.let_value("edge_half", length);
    let length = mul(em, length.clone(), length);
    let length = em.let_value("edge", length);

    // The unit direction, or the x axis where there is hardly a gradient.
    let xx = mul(em, dx.clone(), dx.clone());
    let yy = mul(em, dy.clone(), dy.clone());
    let square = add(em, xx, yy);
    let square = em.let_value("direction_square", square);
    let least = em.f32_const(1.0 / 32768.0);
    let still = em.cmp("<", square.clone(), least);
    let still = em.paren(still);
    let still = em.let_value("still", still);
    let bits = em.float_bits(square);
    let one_bit = em.u32_const(1);
    let bits = em.shr(bits, one_bit);
    let bits = em.paren(bits);
    let magic = em.u32_const(0x5f34_7d74);
    let bits = sub(em, magic, bits);
    let root = em.gamma_bitcast(bits);
    let root = em.select(root, one.clone(), still.clone());
    let root = em.let_value("direction_scale", root);
    let dx = em.select(dx, one.clone(), still);
    let dx = mul(em, dx, root.clone());
    let dx = em.let_value("dir_x", dx);
    let dy = mul(em, dy, root);
    let dy = em.let_value("dir_y", dy);

    // Stretch the kernel along an edge (up to √2 on a diagonal), and move its window from
    // ±√2 texels to slightly beyond ±2.
    let xx = mul(em, dx.clone(), dx.clone());
    let yy = mul(em, dy.clone(), dy.clone());
    let square = add(em, xx, yy);
    let ax = em.abs(dx.clone());
    let ay = em.abs(dy.clone());
    let major = em.max(ax, ay);
    let major = approximate_reciprocal(em, major);
    let stretch = mul(em, square, major);
    let stretch = sub(em, stretch, one.clone());
    let along = mul(em, stretch, length.clone());
    let along = add(em, one.clone(), along);
    let along = em.let_value("along", along);
    let across = mul(em, length.clone(), half.clone());
    let across = sub(em, one.clone(), across);
    let across = em.let_value("across_edge", across);
    let narrowing = em.f32_const(0.5 - (1.0 / 4.0 - 0.04));
    let narrowing = mul(em, narrowing, length);
    let lobe = sub(em, half, narrowing);
    let lobe = em.let_value("lobe", lobe);
    let clip = approximate_reciprocal(em, lobe.clone());
    let clip = em.let_value("clip", clip);

    // Four taps at a time: an approximate Lanczos 2 of the rotated, stretched distance.
    let mut taps = |xs: [f32; 4], ys: [f32; 4], name: &str| {
        let mut offsets = |at: [f32; 4], phase: &Val, axis: &str| {
            let at = at.map(|v| em.f32_const(v));
            let at = em.vec_make(ty(Kind::F32, 4), &at);
            let offset = sub(em, at, phase.clone());
            em.let_value(&format!("{name}_{axis}"), offset)
        };
        let ox = offsets(xs, &x, "x");
        let oy = offsets(ys, &y, "y");
        let xc = mul(em, ox.clone(), dx.clone());
        let ys = mul(em, oy.clone(), dy.clone());
        let vx = add(em, xc, ys);
        let vx = mul(em, vx, along.clone());
        let vx = em.let_value(&format!("{name}_along"), vx);
        let yc = mul(em, oy, dx.clone());
        let xs = mul(em, ox, dy.clone());
        let vy = sub(em, yc, xs);
        let vy = mul(em, vy, across.clone());
        let vy = em.let_value(&format!("{name}_across"), vy);
        let xx = mul(em, vx.clone(), vx);
        let yy = mul(em, vy.clone(), vy);
        let square = add(em, xx, yy);
        let limit = em.vec_splat(Kind::F32, 4, clip.clone());
        let square = em.min(square, limit);
        let square = em.let_value(&format!("{name}_square"), square);
        let slope = em.f32_const(2.0 / 5.0);
        let base = mul(em, square.clone(), slope);
        let base = sub(em, base, one.clone());
        let base = em.let_value(&format!("{name}_base"), base);
        let base = mul(em, base.clone(), base);
        let scale = em.f32_const(25.0 / 16.0);
        let base = mul(em, base, scale);
        let bias = em.f32_const(25.0 / 16.0 - 1.0);
        let base = sub(em, base, bias);
        let window = mul(em, square, lobe.clone());
        let window = sub(em, window, one.clone());
        let window = em.let_value(&format!("{name}_window"), window);
        let window = mul(em, window.clone(), window);
        let weight = mul(em, base, window);
        em.let_value(&format!("{name}_weight"), weight)
    };
    let left = taps([-1.0, 0.0, 0.0, -1.0], [1.0, 1.0, 0.0, 0.0], "ijfe");
    let right = taps([1.0, 2.0, 2.0, 1.0], [1.0, 1.0, 0.0, 0.0], "klhg");
    let outer = taps([0.0, 1.0, 1.0, 0.0], [-1.0, -1.0, 2.0, 2.0], "bcon");
    let total = add(em, left.clone(), right.clone());
    let total = add(em, total, outer.clone());
    let ones = splat(em, 4, 1.0);
    let total = em.dot(total, ones);
    let sums = [0, 1, 2].map(|channel| {
        let top = em.swizzle(bczz[channel].clone(), "xy");
        let bottom = em.swizzle(zzon[channel].clone(), "zw");
        let ends = em.vec_make(ty(Kind::F32, 4), &[top, bottom]);
        let a = em.dot(ijfe[channel].clone(), left.clone());
        let b = em.dot(klhg[channel].clone(), right.clone());
        let c = em.dot(ends, outer.clone());
        let sum = add(em, a, b);
        add(em, sum, c)
    });
    let sum = em.vec_make(ty(Kind::F32, 3), &sums);
    let rgb = div(em, sum, total);
    let rgb = em.clamp(rgb, low, high);
    finish(em, rgb);
}

/// Robust contrast-adaptive sharpening of the EASU output, texel for texel: a negative lobe
/// on the four neighbours, as strong as keeps every channel in 0–1, times `sharpness` (the
/// linear scale; AMD's stops are its negated base-2 logarithm). The last division is exact,
/// where AMD's estimate would darken flat colours by a level.
pub(crate) fn rcas(em: &mut (impl Emit + ?Sized), texel: Val, size: Val, sharpness: Val) {
    let one = splat(em, 2, 1.0);
    let last = sub(em, size, one);
    let last = em.let_value("last_texel", last);
    let e = rgb_load(em, texel.clone());
    let e = em.let_value("e", e);
    let ring = [
        ("b", [0.0, -1.0]),
        ("d", [-1.0, 0.0]),
        ("f", [1.0, 0.0]),
        ("h", [0.0, 1.0]),
    ]
    .map(|(name, offset)| {
        let at = cell_texel(em, texel.clone(), last.clone(), offset);
        let rgb = rgb_load(em, at);
        em.let_value(name, rgb)
    });
    let (low, high) = cell_range(em, ring.clone());
    let low = em.let_value("low", low);
    let high = em.let_value("high", high);

    // Where the ring is all 0 or all 1 AMD's quotients are 0/0 and `max` drops the NaN, which
    // these languages do not promise. A tiny bias gives those limits the same value.
    const TINY: f32 = 1.0 / 1_048_576.0;
    let tiny = em.f32_const(TINY);
    let four = em.f32_const(4.0);
    let numerator = em.min(low.clone(), e.clone());
    let numerator = add(em, numerator, tiny);
    let denominator = mul(em, high.clone(), four.clone());
    let bias = em.f32_const(4.0 * TINY);
    let denominator = add(em, denominator, bias);
    let hit_low = div(em, numerator, denominator);
    let zero = em.f32_const(0.0);
    let hit_low = sub(em, zero.clone(), hit_low);
    let brightest = em.max(high, e.clone());
    let peak = em.f32_const(1.0 + TINY);
    let numerator = sub(em, peak, brightest);
    let denominator = mul(em, low, four.clone());
    let bias = em.f32_const(4.0 + 4.0 * TINY);
    let denominator = sub(em, denominator, bias);
    let hit_high = div(em, numerator, denominator);
    let lobes = em.max(hit_low, hit_high);
    let lobes = em.let_value("lobes", lobes);
    let [r, g, b] = ['x', 'y', 'z'].map(|letter| em.component(lobes.clone(), letter));
    let lobe = em.max(r, g);
    let lobe = em.max(lobe, b);
    let limit = em.f32_const(-(0.25 - 1.0 / 16.0));
    let lobe = em.clamp(lobe, limit, zero);
    let lobe = mul(em, lobe, sharpness);
    let lobe = em.let_value("lobe", lobe);

    let weight = mul(em, lobe.clone(), four);
    let one = em.f32_const(1.0);
    let weight = add(em, weight, one);
    let [b, d, f, h] = ring;
    let upper = add(em, b, d);
    let lower = add(em, f, h);
    let sum = add(em, upper, lower);
    let sum = mul(em, sum, lobe);
    let sum = add(em, sum, e);
    let rgb = div(em, sum, weight);
    finish(em, rgb);
}
