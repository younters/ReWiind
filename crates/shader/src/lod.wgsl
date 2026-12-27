// The derivative magnitude uses 16 fractional bits. Normalize its leading bit
// to bit 31, then compare against ceil(2^(n/16) * 2^31) for each fractional step.
fn lod16(dx: vec2<f32>, dy: vec2<f32>, divisor: vec2<f32>, scale: f32, bias: i32, mode: u32) -> i32 {
    let d = max(abs(dx), abs(dy)) / divisor;
    let rho = max(d.x, d.y) * scale;
    let fixed_rho = max(1u, u32(floor(min(select(0.0, rho, rho >= 0.0), 16384.0) * 65536.0)));
    let exponent = firstLeadingBit(fixed_rho);
    let mantissa = fixed_rho << (31u - exponent);
    let thresholds = array<u32, 15>(
        2242560872u, 2341847524u, 2445529972u, 2553802834u, 2666869345u,
        2784941738u, 2908241643u, 3037000500u, 3171460000u, 3311872530u,
        3458501654u, 3611622603u, 3771522797u, 3938502376u, 4112874774u);
    var fraction = 0;
    for (var i = 0u; i < 15u; i++) {
        fraction += i32(mantissa >= thresholds[i]);
    }
    let upper = i32(mode >> 16u);
    let lower = min(i32((mode >> 8u) & 255u), upper);
    return clamp((i32(exponent) - 16) * 16 + fraction + bias, lower, upper);
}

fn sample_lod(image: texture_2d<f32>, mag: sampler, minify: sampler, uv: vec2<f32>, lod: i32, mode: u32) -> vec4<f32> {
    if (lod == 0) {
        return textureSampleLevel(image, mag, uv, 0.0);
    }
    let mip = (mode >> 5u) & 3u;
    if (mip == 0u || mip == 3u) {
        return textureSampleLevel(image, minify, uv, 0.0);
    }
    // The guest LOD selects the filter. The bound view limits the available levels.
    let available_lod = min(lod, i32(textureNumLevels(image) - 1u) * 16);
    if (mip == 1u) {
        return textureSampleLevel(image, minify, uv, f32((available_lod + 8) >> 4u));
    }
    let base = available_lod >> 4u;
    let first = textureSampleLevel(image, minify, uv, f32(base));
    let weight = available_lod & 15;
    if (weight != 0) {
        let second = textureSampleLevel(image, minify, uv, f32(base + 1));
        return (first * f32(16 - weight) + second * f32(weight)) / 16.0;
    }
    return first;
}
