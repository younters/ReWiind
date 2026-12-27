// Integrate along the major axis of the projected pixel footprint in texel space.
// The ordinary sampler supplies wrap, linear filtering and the guest's mip mode and clamps.
fn anisotropic(
    image: texture_2d<f32>, gx_sampler: sampler, uv: vec2<f32>,
    dx: vec2<f32>, dy: vec2<f32>, limit: f32, size: vec2<f32>,
) -> vec4<f32> {
    // Replacement pixels can be larger than the logical GX mip chain. Preserve
    // the guest LOD while integrating over the same normalized footprint.
    let physical_size = vec2<f32>(textureDimensions(image));
    let relative = size / physical_size;
    let x = dx * size;
    let y = dy * size;
    if (!(max(dot(x, x), dot(y, y)) > 1.0)) {
        return textureSampleGrad(image, gx_sampler, uv, dx * relative, dy * relative);
    }
    let a = dot(vec2(x.x, y.x), vec2(x.x, y.x));
    let b = x.x * x.y + y.x * y.y;
    let d = dot(vec2(x.y, y.y), vec2(x.y, y.y));
    let delta = length(vec2(a - d, 2.0 * b));
    let eigenvalue = 0.5 * (a + d + delta);
    let major = sqrt(eigenvalue);
    if (!(major < 1.0e12)) {
        return textureSampleGrad(image, gx_sampler, uv, dx * relative, dy * relative);
    }
    let minor = sqrt(max(0.0, 0.5 * (a + d - delta)));
    let taps = ceil(clamp(major / max(1.0, minor), 1.0, limit));
    if (taps <= 1.0) {
        return textureSampleGrad(image, gx_sampler, uv, dx * relative, dy * relative);
    }
    let axis = select(vec2(b, eigenvalue - a), vec2(eigenvalue - d, b), a >= d);
    let span = normalize(axis) * major / size;
    // Keep minification on the linear min filter even for a sub-texel minor axis.
    let width = max(1.0001, max(minor, major / taps));
    let tap_dx = vec2(width / physical_size.x, 0.0);
    let tap_dy = vec2(0.0, width / physical_size.y);
    var colour = vec4<f32>(0.0);
    for (var i = 0.0; i < taps; i += 1.0) {
        let offset = ((i + 0.5) / taps - 0.5) * span;
        colour += textureSampleGrad(image, gx_sampler, uv + offset, tap_dx, tap_dy);
    }
    return colour / taps;
}
