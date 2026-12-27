fn sample_efb(relative: vec2<i32>) -> vec4<u32> {
    var origin = p.rect.xy * current_efb_scale();
    if (wide_copy) { origin.x = p.formats.z; }
    let at = vec2<i32>(origin) + relative;
    if (any(at < vec2(0)) || any(at >= vec2<i32>(textureDimensions(colour)))) {
        return vec4(0u, 0u, 0u, select(255u, 0u, current_source_format() == 1u));
    }
    if (current_source_format() == 3u) {
        let z = u32(round(textureLoad(depth, at, 0) * 16777215.));
        return vec4(z >> 16u, (z >> 8u) & 255u, z & 255u, 255u);
    }
    return read_colour(at);
}

fn decode_colour(sample: vec4<f32>) -> vec4<u32> {
    var c = vec4<u32>(round(sample * 255.));
    switch current_source_format() {
        case 1u: { c = vec4(widen(c.r, 6u), widen(c.g, 6u), widen(c.b, 6u), widen(c.a, 6u)); }
        case 2u: { c = vec4(widen(c.r, 5u), widen(c.g, 6u), widen(c.b, 5u), 255u); }
        default: { c.a = 255u; }
    }
    return c;
}

fn filter_line(at: vec2<i32>) -> vec4<u32> {
    if (!current_copy_filter()) {
        return min(vec4(255u), sample_efb(at) * p.weights.y / 64u);
    }
    let scale = i32(current_efb_scale());
    let top = select(at.y - scale, max(at.y - scale, at.y % scale), (current_copy_control() & 1u) != 0u);
    let last = i32(p.rect.w - 1u) * scale + at.y % scale;
    let bottom = select(at.y + scale, min(at.y + scale, last), (current_copy_control() & 2u) != 0u);
    return min(vec4(255u), (
        sample_efb(vec2(at.x, top)) * p.weights.x +
        sample_efb(at) * p.weights.y +
        sample_efb(vec2(at.x, bottom)) * p.weights.z
    ) / 64u);
}

fn widen(v: u32, bits: u32) -> u32 {
    let n = v >> (8u - bits);
    return (n << (8u - bits)) | (n >> (2u * bits - 8u));
}

@fragment
fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let coordinate = vec2<u32>(position.xy);
    let scale = current_efb_scale();
    let step = current_copy_step();
    let scaled_y = coordinate.y * current_frame_scale() / 256u;
    let at = vec2(coordinate.x, scaled_y) / scale * step * scale +
        vec2(coordinate.x, scaled_y) % scale;
    var c = vec4(0u);
    let format = current_copy_format();
    if (current_source_format() == 3u && format != 16u) {
        c = sample_efb(vec2<i32>(at));
        switch format {
            case 0u: { c = vec4((c.r & 240u) | (c.r >> 4u)); }
            case 1u, 8u: { c = vec4(c.r); }
            case 3u: { c = vec4(c.g, c.g, c.g, c.r); }
            case 9u: { c = vec4(c.g); }
            case 10u: { c = vec4(c.b); }
            case 11u: { c = vec4(vec3(c.r), c.g); }
            case 12u: { c = vec4(c.b, c.b, c.b, c.g); }
            default: {}
        }
    } else {
        var edge = (p.rect.zw - 1u) * scale + at % scale;
        if (wide_copy) { edge.x = p.formats.w - 1u; }
        for (var y = 0u; y < step; y++) {
            for (var x = 0u; x < step; x++) {
                c += filter_line(vec2<i32>(min(at + vec2(x,y) * scale, edge)));
            }
        }
        c /= step * step;
        if (((current_copy_control() >> 7u) & 3u) != 0u) {
            c = vec4<u32>(round(pow(vec4<f32>(c) / 255., vec4(bitcast<f32>(p.weights.w))) * 255.));
        }
        if (format < 4u && (current_copy_control() & 32768u) != 0u) {
            c.r = ((66u*c.r + 129u*c.g + 25u*c.b + 128u) >> 8u) + 16u;
        }
        switch format {
            case 0u: { c = vec4(widen(c.r,4u)); }
            case 1u, 8u: { c = vec4(c.r); }
            case 2u: { c = vec4(vec3(widen(c.r,4u)), widen(c.a,4u)); }
            case 3u: { c = vec4(vec3(c.r), c.a); }
            case 4u: { c = vec4(widen(c.r,5u), widen(c.g,6u), widen(c.b,5u), 255u); }
            case 5u: {
                if (c.a >= 224u) { c = vec4(widen(c.r,5u), widen(c.g,5u), widen(c.b,5u), 255u); }
                else {
                    let a = c.a >> 5u;
                    c = vec4(widen(c.r,4u), widen(c.g,4u), widen(c.b,4u), (a << 5u) | (a << 2u) | (a >> 1u));
                }
            }
            case 7u: { c = vec4(c.a); }
            case 9u: { c = vec4(c.g); }
            case 10u: { c = vec4(c.b); }
            case 11u: { c = vec4(vec3(c.r), c.g); }
            case 12u: { c = vec4(vec3(c.g), c.b); }
            default: {}
        }
    }
    return vec4<f32>(c) / 255.;
}
