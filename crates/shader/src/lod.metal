// Integer level selection, corresponding to lod.wgsl.
static int lod16(float2 dx, float2 dy, float2 divisor, float scale, int bias, uint mode) {
    auto d = max(abs(dx), abs(dy)) / divisor;
    auto rho = max(d.x, d.y) * scale;
    auto fixed_rho = max(1u, uint(floor(min(rho >= 0.0f ? rho : 0.0f, 16384.0f) * 65536.0f)));
    auto exponent = 31u - clz(fixed_rho);
    auto mantissa = fixed_rho << (31u - exponent);
    constexpr uint thresholds[] = {
        2242560872u, 2341847524u, 2445529972u, 2553802834u, 2666869345u,
        2784941738u, 2908241643u, 3037000500u, 3171460000u, 3311872530u,
        3458501654u, 3611622603u, 3771522797u, 3938502376u, 4112874774u
    };
    int fraction = 0;
    for (auto threshold : thresholds) {
        fraction += int(mantissa >= threshold);
    }
    auto upper = int(mode >> 16u);
    auto lower = min(int((mode >> 8u) & 255u), upper);
    return clamp((int(exponent) - 16) * 16 + fraction + bias, lower, upper);
}

static float4 sample_lod(texture2d<float> image, sampler mag, sampler minify, float2 uv, int lod, uint mode) {
    if (lod == 0) {
        return image.sample(mag, uv, level(0.0));
    }
    auto mip = (mode >> 5u) & 3u;
    if (mip == 0u || mip == 3u) {
        return image.sample(minify, uv, level(0.0));
    }
    auto available_lod = min(lod, int(image.get_num_mip_levels() - 1u) * 16);
    if (mip == 1u) {
        return image.sample(minify, uv, level(float((available_lod + 8) >> 4u)));
    }
    auto base = available_lod >> 4u;
    auto first = image.sample(minify, uv, level(float(base)));
    auto weight = available_lod & 15;
    if (weight != 0) {
        auto second = image.sample(minify, uv, level(float(base + 1)));
        return (first * float(16 - weight) + second * float(weight)) / 16.0f;
    }
    return first;
}
