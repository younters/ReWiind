//! AMD FidelityFX Super Resolution 1.0 (EASU and RCAS) as plain CPU code, the reference the
//! emitted shader is compared with. Ported from the 32-bit path of `ffx_fsr1.h` v1.20210629
//! (github.com/GPUOpen-Effects/FidelityFX-FSR, commit a21ffb8f6c13233ba336352bdff293894c706575).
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

pub type Rgb = [f32; 3];

/// A picture of 0–1 perceptual colours whose edge texels extend outwards.
#[derive(Clone)]
pub struct Image {
    pub size: [usize; 2],
    pub texels: Vec<Rgb>,
}

impl Image {
    pub fn at(&self, x: i32, y: i32) -> Rgb {
        let [w, h] = self.size;
        let x = x.clamp(0, w as i32 - 1) as usize;
        let y = y.clamp(0, h as i32 - 1) as usize;
        self.texels[y * w + x]
    }

    /// What an 8-bit render target keeps.
    pub fn quantized(mut self) -> Self {
        for value in self.texels.iter_mut().flatten() {
            *value = (value.clamp(0.0, 1.0) * 255.0).round() / 255.0;
        }
        self
    }
}

fn approximate_reciprocal(a: f32) -> f32 {
    f32::from_bits(0x7ef0_7ebb_u32.wrapping_sub(a.to_bits()))
}

fn approximate_reciprocal_root(a: f32) -> f32 {
    f32::from_bits(0x5f34_7d74_u32.wrapping_sub(a.to_bits() >> 1))
}

/// Twice the approximate luminance.
fn luma([r, g, b]: Rgb) -> f32 {
    b * 0.5 + (r * 0.5 + g)
}

/// Edge-adaptive spatial upsampling of `source` to `size`.
pub fn easu(source: &Image, size: [usize; 2]) -> Image {
    let scale = [0, 1].map(|i| source.size[i] as f32 / size[i] as f32);
    let mut texels = Vec::with_capacity(size[0] * size[1]);
    for y in 0..size[1] {
        for x in 0..size[0] {
            let px = (x as f32 + 0.5) * scale[0] - 0.5;
            let py = (y as f32 + 0.5) * scale[1] - 0.5;
            texels.push(easu_pixel(
                source,
                [px.floor() as i32, py.floor() as i32],
                [px - px.floor(), py - py.floor()],
            ));
        }
    }
    Image { size, texels }
}

fn easu_pixel(source: &Image, [fx, fy]: [i32; 2], [px, py]: [f32; 2]) -> Rgb {
    let tap = |x: i32, y: i32| source.at(fx + x, fy + y);
    let light = |x: i32, y: i32| luma(tap(x, y));
    let mut dir = [0.0_f32; 2];
    let mut len = 0.0_f32;
    // One '+' of luminances around each of the four nearest texels, weighted bilinearly.
    for (x, y, w) in [
        (0, 0, (1.0 - px) * (1.0 - py)),
        (1, 0, px * (1.0 - py)),
        (0, 1, (1.0 - px) * py),
        (1, 1, px * py),
    ] {
        let centre = light(x, y);
        for (axis, before, after) in [
            (0, light(x - 1, y), light(x + 1, y)),
            (1, light(x, y - 1), light(x, y + 1)),
        ] {
            let steepest = (after - centre).abs().max((centre - before).abs());
            let slope = after - before;
            dir[axis] += slope * w;
            let run = (slope.abs() * approximate_reciprocal(steepest)).clamp(0.0, 1.0);
            len += run * run * w;
        }
    }
    let square = dir[0] * dir[0] + dir[1] * dir[1];
    if square < 1.0 / 32768.0 {
        dir[0] = 1.0;
    } else {
        let root = approximate_reciprocal_root(square);
        dir = dir.map(|v| v * root);
    }
    len *= 0.5;
    len *= len;
    let stretch = (dir[0] * dir[0] + dir[1] * dir[1])
        * approximate_reciprocal(dir[0].abs().max(dir[1].abs()));
    let len2 = [1.0 + (stretch - 1.0) * len, 1.0 - 0.5 * len];
    let lobe = 0.5 + ((1.0 / 4.0 - 0.04) - 0.5) * len;
    let clip = approximate_reciprocal(lobe);

    let mut sum = [0.0_f32; 3];
    let mut weight = 0.0_f32;
    for (x, y) in [
        (0, -1),
        (1, -1),
        (-1, 1),
        (0, 1),
        (0, 0),
        (-1, 0),
        (1, 1),
        (2, 1),
        (2, 0),
        (1, 0),
        (1, 2),
        (0, 2),
    ] {
        let off = [x as f32 - px, y as f32 - py];
        let vx = (off[0] * dir[0] + off[1] * dir[1]) * len2[0];
        let vy = (off[1] * dir[0] - off[0] * dir[1]) * len2[1];
        let distance = (vx * vx + vy * vy).min(clip);
        let base = 2.0 / 5.0 * distance - 1.0;
        let window = lobe * distance - 1.0;
        let w = (25.0 / 16.0 * base * base - (25.0 / 16.0 - 1.0)) * (window * window);
        let colour = tap(x, y);
        for channel in 0..3 {
            sum[channel] += colour[channel] * w;
        }
        weight += w;
    }
    let near = [tap(0, 0), tap(1, 0), tap(0, 1), tap(1, 1)];
    std::array::from_fn(|channel| {
        let values = near.map(|colour| colour[channel]);
        let low = values.into_iter().fold(f32::INFINITY, f32::min);
        let high = values.into_iter().fold(f32::NEG_INFINITY, f32::max);
        (sum[channel] / weight).max(low).min(high)
    })
}

/// Robust contrast-adaptive sharpening. `sharpness` is the linear scale of the lobe:
/// AMD's stops of reduction are its negated base-2 logarithm. Where a ring is all 0 or all 1
/// the original divides zero by zero and relies on `max` dropping the NaN; `TINY` gives
/// those limits the same value without one. The last division is exact, not AMD's estimate.
pub fn rcas(source: &Image, sharpness: f32) -> Image {
    const TINY: f32 = 1.0 / 1_048_576.0;
    let mut texels = Vec::with_capacity(source.texels.len());
    for y in 0..source.size[1] as i32 {
        for x in 0..source.size[0] as i32 {
            let e = source.at(x, y);
            let ring = [(0, -1), (-1, 0), (1, 0), (0, 1)].map(|(dx, dy)| source.at(x + dx, y + dy));
            let mut lobe = f32::NEG_INFINITY;
            for channel in 0..3 {
                let values = ring.map(|colour| colour[channel]);
                let low = values.into_iter().fold(f32::INFINITY, f32::min);
                let high = values.into_iter().fold(f32::NEG_INFINITY, f32::max);
                let hit_low = (low.min(e[channel]) + TINY) / (4.0 * high + 4.0 * TINY);
                let hit_high =
                    (1.0 + TINY - high.max(e[channel])) / (4.0 * low - (4.0 + 4.0 * TINY));
                lobe = lobe.max((-hit_low).max(hit_high));
            }
            let lobe = lobe.clamp(-(0.25 - 1.0 / 16.0), 0.0) * sharpness;
            texels.push(std::array::from_fn(|channel| {
                let sum: f32 = ring.iter().map(|colour| lobe * colour[channel]).sum();
                (sum + e[channel]) / (4.0 * lobe + 1.0)
            }));
        }
    }
    Image {
        size: source.size,
        texels,
    }
}
