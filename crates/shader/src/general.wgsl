// 04d. All texture operations have explicit gradients or levels. The derivative
// inputs are evaluated before entering any pixel-dependent control flow.
struct Coord {
    st: vec2<i32>,
    dx: vec2<f32>,
    dy: vec2<f32>,
}

fn coordinate(stq: vec3<f32>, size: vec2<f32>) -> Coord {
    let t = regular_texels(stq, size);
    return Coord(coord24(vec2<i32>(floor(t * 128.0))), dpdxCoarse(t), dpdyCoarse(t));
}

fn lookup(map: u32, st: vec2<i32>, source: Coord, shifts: vec2<u32>) -> vec4<i32> {
    let inv = u.map_sizes[map].zw;
    let uv = vec2<f32>(st) / 128.0 * inv;
    let bias = (u.z_offset[1u + map / 4u] << (24u - (map % 4u) * 8u)) >> 24u;
    let divisor = vec2<f32>(vec2<u32>(1u) << shifts);
    let mode = u32(u.coord_sizes[map].z);
    let fixed_lod = (u.control.x & (256u << map)) != 0u;
    var lod = 0;
    if (!fixed_lod) {
        lod = lod16(source.dx, source.dy, divisor, u.fog_params.z, bias, mode);
    }
    var texel: vec4<f32>;
    switch map {
        // MAP_CASES
        default: { return vec4<i32>(255); }
    }
    return vec4<i32>(round(texel * 255.0));
}

fn wrap_axis(v: i32, mode: u32) -> i32 {
    if (mode == 0u) { return v; }
    if (mode == 6u) { return 0; }
    return v & ((65536i >> mode) - 1);
}

fn stage_coord(word: u32, base: vec2<i32>, previous: vec2<i32>, sample: vec3<i32>) -> vec2<i32> {
    var coord = vec2(wrap_axis(base.x, (word >> 4u) & 7u), wrap_axis(base.y, (word >> 7u) & 7u));
    let matrix = (word >> 11u) & 3u;
    if (matrix != 0u) {
        let fmt = (word >> 18u) & 3u;
        let mask = vec4<i32>(255,31,15,7)[fmt];
        let bias = select(1, -128, fmt == 0u);
        let flags = vec3(word >> 20u) & vec3(1u,2u,4u);
        let ind = (sample & vec3(mask)) + select(vec3(0), vec3(bias), flags != vec3(0u));
        let row = (matrix - 1u) * 2u;
        let s = u.matrices[row];
        let kind = (word >> 13u) & 3u;
        var delta: vec2<i32>;
        if (kind == 0u) {
            delta = vec2(dot(s.xyz,ind), dot(u.matrices[row+1u].xyz,ind)) >> vec2(3u);
        } else {
            delta = (base * ind[kind-1u]) >> vec2(8u);
        }
        if (s.w < 0) { coord += delta >> vec2(u32(-s.w)); }
        else if (s.w < 24) { coord += delta << vec2(u32(s.w)); }
    }
    if ((word & 1024u) != 0u) { coord += previous; }
    return coord24(coord);
}

fn swizzle(c: vec4<i32>, swap: u32) -> vec4<i32> {
    return vec4(c[swap & 3u], c[(swap >> 2u) & 3u], c[(swap >> 4u) & 3u], c[swap >> 6u]);
}

fn konst(k: u32) -> i32 {
    if (k >= 16u) { return u.constants[k & 3u][(k - 16u) >> 2u]; }
    if (k >= 8u) { return 0; }
    return array<i32,8>(255,223,191,159,128,96,64,32)[k];
}

fn constant_colour(k: u32) -> vec3<i32> {
    if (k >= 12u && k < 16u) { return u.constants[k-12u].rgb; }
    return vec3(konst(k));
}

// The alpha comparison for packed modes reads the colour operands, even
// when the colour operation is ordinary arithmetic.
fn combine(a: vec4<i32>, b: vec4<i32>, c: vec4<i32>, d: vec4<i32>, op: u32) -> vec4<i32> {
    let bias = (op >> 16u) & 3u;
    let subtract = (op & 0x40000u) != 0u;
    let scale = (op >> 20u) & 3u;
    var value: vec4<i32>;
    if (bias == 3u) {
        var test = select(a > b, a == b, subtract);
        if (scale != 3u) {
            let weights = vec3(1, select(0,256,scale >= 1u), select(0,65536,scale == 2u));
            let x = dot(a.rgb,weights);
            let y = dot(b.rgb,weights);
            test = vec4(select(x > y, x == y, subtract));
        }
        value = d + select(vec4(0), c, test);
    } else {
        let factor = c + (c >> vec4(7u));
        let t = a * (vec4(256) - factor) + b * factor;
        let offset = vec4<i32>(0,128,-128,0)[bias];
        let shift = vec4(select(scale, 0u, scale == 3u));
        let rounding = select(select(128,127,subtract), 0, scale == 3u);
        let term = ((t << shift) + vec4(rounding)) >> vec4(8u);
        value = ((d + vec4(offset)) << shift) + select(term, -term, subtract);
        if (scale == 3u) { value = value >> vec4(1u); }
    }
    if ((op & 0x80000u) != 0u) { return clamp(value, vec4(0), vec4(255)); }
    return clamp(value, vec4(-1024), vec4(1023));
}

fn alpha_compare(a: i32, ref_value: i32, op: u32) -> bool {
    let relation = select(select(4u,2u,a == ref_value),1u,a < ref_value);
    return (op & relation) != 0u;
}

fn fogged(pixel: vec4<i32>, z: i32, mode: u32) -> vec4<i32> {
    let kind = mode & 7u;
    if (kind == 0u) { return pixel; }
    let fog_a = zero_nan(u.fog_params.x);
    let fog_c = zero_nan(u.fog_params.y);
    var eye_z = 1.0;
    if ((mode & 8u) != 0u) {
        eye_z = fog_a * f32(z) / 16777215.0;
    } else {
        let denominator = u.fog_z.x - (z >> u32(u.fog_z.y));
        if (denominator != 0) { eye_z = fog_a * 16777215.0 / f32(denominator); }
    }
    let f = clamp(zero_nan(eye_z - fog_c), 0.0, 1.0);
    var amount = f;
    switch kind {
        case 4u: { amount = 1.0 - exp2(-8.0 * f); }
        case 5u: { amount = 1.0 - exp2(-8.0 * f * f); }
        case 6u: { amount = exp2(-8.0 * (1.0 - f)); }
        case 7u: { amount = exp2(-8.0 * (1.0 - f) * (1.0 - f)); }
        default: {}
    }
    let factor = i32(floor(256.0 * zero_nan(amount)));
    return vec4((pixel.rgb * (256 - factor) + u.fog_colour.rgb * factor) >> vec3(8u),pixel.a);
}

struct FragmentOut {
    @location(0) colour: vec4<f32>,
    @builtin(frag_depth) depth: f32,
}

fn shade(in: VertexOut, depth: f32, alpha_pass: bool) -> FragmentOut {
    var coords: array<Coord,9>;
    // COORDS
    var indirect: array<vec3<i32>,5>;
    for (var i = 0u; i < 4u; i++) {
        let s = u.indirect[i];
        if (s != 0u) {
            let source = coords[(s >> 4u) & 15u];
            let shift = vec2((s >> 8u) & 15u, (s >> 12u) & 15u);
            indirect[i] = lookup((s >> 1u) & 7u, source.st >> shift, source, shift).abg;
        }
    }
    let colours = array<vec4<i32>,2>(vec4<i32>(floor(in.raster0)), vec4<i32>(floor(in.raster1)));
    var reg = u.colours;
    var result: vec4<i32>;
    var coord: vec2<i32>;
    var texel: vec4<i32>;
    for (var i = 0u; i < (u.control.x & 255u); i++) {
        let inst = u.stages[i];
        let source = coords[inst.z & 15u];
        coord = stage_coord(inst.z, source.st, coord, indirect[(inst.z >> 15u) & 7u]);
        let map = inst.w & 15u;
        texel = vec4(255);
        if (map < 8u) { texel = lookup(map, coord, source, vec2(0u)); }
        let texture = swizzle(texel,inst.x >> 24u);
        let channel = (inst.w >> 4u) & 7u;
        var raster = vec4<i32>(0);
        if (channel < 2u) {
            raster = swizzle(colours[channel] & vec4(255), inst.y >> 24u);
        } else if (channel == 5u || channel == 6u) {
            let component = (inst.w >> 19u) & 3u;
            if (component != 0u) {
                let bump = indirect[(inst.w >> 17u) & 3u][component - 1u] & i32(inst.w >> 21u);
                raster = vec4(select(bump,bump | (bump >> 5u), channel == 6u));
            }
        }
        let k = vec4(constant_colour((inst.w >> 7u) & 31u),konst((inst.w >> 12u) & 31u));
        var values = array<vec4<i32>,8>(reg[0],reg[1],reg[2],reg[3],texture,raster,k,vec4(0));
        var args: array<vec4<i32>,4>;
        for (var j = 0u; j < 4u; j++) {
            let sel = (inst.x >> (12u-4u*j)) & 15u;
            let a = (inst.y >> (13u-3u*j)) & 7u;
            let v = values[sel >> 1u];
            var rgb = select(v.rgb,v.aaa,(sel & 1u) != 0u);
            if (sel == 12u) { rgb = vec3(255); }
            if (sel == 13u) { rgb = vec3(128); }
            if (sel == 14u) { rgb = k.rgb; }
            args[j] = vec4(rgb,values[a].a) & vec4(select(255,-1,j == 3u));
        }
        let rgb = combine(args[0],args[1],args[2],args[3],inst.x).rgb;
        let alpha = combine(args[0],args[1],args[2],args[3],inst.y).a;
        let cd = (inst.x >> 22u) & 3u;
        let ad = (inst.y >> 22u) & 3u;
        reg[cd] = vec4(rgb,reg[cd].a);
        reg[ad] = vec4(reg[ad].rgb,alpha);
        result = vec4(rgb,alpha) & vec4(255);
    }
    let test = u.control.y;
    let a = alpha_compare(result.a,u.alpha_refs.x,test & 7u);
    let b = alpha_compare(result.a,u.alpha_refs.y,(test >> 3u) & 7u);
    if (!array<bool,4>(a && b, a || b, a != b, a == b)[test >> 6u]) { discard; }
    let mode = u.control.z;
    var z = min(0xffffff, i32(clamp(depth,0.0,1.0) * 16777215.0 + 0.5));
    if ((mode >> 6u) != 0u) {
        let zs = vec3(texel.a, (texel.a << 8u) | texel.r, (texel.r << 16u) | (texel.g << 8u) | texel.b);
        z = (zs[(mode >> 4u) & 3u] + u.z_offset.x + select(0,z,(mode >> 6u) == 1u)) & 0xffffff;
    }
    var pixel = fogged(result,z,mode);
    let flags = select(u.control.w,18u,alpha_pass);
    if ((flags & 256u) != 0u) { pixel = vec4(i32(flags >> 9u)); }
    else if ((flags & 128u) != 0u) { pixel = vec4(255) - pixel; }
    if ((flags & 16u) != 0u) { pixel.a = u.alpha_refs.z; }
    switch (flags & 15u) {
        case 0u: {}
        case 2u: { pixel = (pixel & vec4(252)) | (pixel >> vec4(6u)); }
        case 3u: {
            pixel = (pixel & vec4(248,252,248,0)) | (pixel >> vec4(5u,6u,5u,0u));
            pixel.a = 255;
        }
        default: { pixel.a = 255; }
    }
    if ((flags & 64u) != 0u) { z = (pixel.r << 16u) | (pixel.g << 8u) | pixel.b; }
    else if ((flags & 32u) != 0u) { z &= 0xffff00; }
    return FragmentOut(vec4<f32>(pixel) / 255.0, f32(z) / 16777215.0);
}

@fragment fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    return shade(in, in.position.z, false).colour;
}
@fragment fn fs_alpha(in: VertexOut) -> @location(0) vec4<f32> {
    return shade(in, in.position.z, true).colour;
}
@fragment fn fs_depth(in: VertexOut) -> FragmentOut {
    return shade(in, in.position.z, false);
}
@fragment fn fs_alpha_depth(in: VertexOut) -> FragmentOut {
    return shade(in, in.position.z, true);
}
@fragment fn fs_early(in: VertexOut) -> @location(0) vec4<f32> {
    return vec4(0.0);
}
@fragment fn fs_early_depth(in: VertexOut) -> FragmentOut {
    let z = min(0xffffff, i32(clamp(in.position.z,0.0,1.0) * 16777215.0 + 0.5));
    return FragmentOut(vec4(0.0), f32(z & 0xffff00) / 16777215.0);
}
