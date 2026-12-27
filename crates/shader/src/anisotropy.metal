// Integrate along the major axis of the projected pixel footprint in texel space.
// The ordinary sampler supplies wrap, linear filtering and the guest's mip mode and clamps.
static float4 anisotropic(
    texture2d<float> image, sampler gx_sampler, float2 uv,
    float2 dx, float2 dy, float limit, float2 size
) {
    // Replacement pixels can be larger than the logical GX mip chain. Preserve
    // the guest LOD while integrating over the same normalized footprint.
    auto physical_size = float2(image.get_width(), image.get_height());
    auto relative = size / physical_size;
    auto x = dx * size;
    auto y = dy * size;
    if (!(max(dot(x, x), dot(y, y)) > 1.0)) {
        return image.sample(gx_sampler, uv, gradient2d(dx * relative, dy * relative));
    }
    auto a = dot(float2(x.x, y.x), float2(x.x, y.x));
    auto b = x.x * x.y + y.x * y.y;
    auto d = dot(float2(x.y, y.y), float2(x.y, y.y));
    auto delta = length(float2(a - d, 2.0 * b));
    auto eigenvalue = 0.5 * (a + d + delta);
    auto major = sqrt(eigenvalue);
    if (!(major < 1.0e12)) {
        return image.sample(gx_sampler, uv, gradient2d(dx * relative, dy * relative));
    }
    auto minor = sqrt(max(0.0, 0.5 * (a + d - delta)));
    auto taps = ceil(clamp(major / max(1.0, minor), 1.0, limit));
    if (taps <= 1.0) {
        return image.sample(gx_sampler, uv, gradient2d(dx * relative, dy * relative));
    }
    auto axis = select(float2(b, eigenvalue - a), float2(eigenvalue - d, b), a >= d);
    auto span = normalize(axis) * major / size;
    // Keep minification on the linear min filter even for a sub-texel minor axis.
    auto width = max(1.0001, max(minor, major / taps));
    auto tap_dx = float2(width / physical_size.x, 0.0);
    auto tap_dy = float2(0.0, width / physical_size.y);
    auto colour = float4(0.0);
    for (float i = 0.0; i < taps; i += 1.0) {
        auto offset = ((i + 0.5) / taps - 0.5) * span;
        colour += image.sample(gx_sampler, uv + offset, gradient2d(tap_dx, tap_dy));
    }
    return colour / taps;
}
