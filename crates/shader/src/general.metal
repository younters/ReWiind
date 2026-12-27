// 04d. All texture operations have explicit gradients or levels. The derivative
// inputs are evaluated before entering any pixel-dependent control flow.
struct Coord {
    int2 st;
    float2 dx;
    float2 dy;
};

static Coord coordinate(float3 stq, float2 size) {
    auto t = regular_texels(stq, size);
    Coord result;
    result.st = coord24(float_to_int2(floor(t * 128.0)));
    result.dx = dfdx(t);
    result.dy = dfdy(t);
    return result;
}

static int4 lookup(
    uint map, int2 st, Coord source, uint2 shifts,
    constant Uniforms& u,
    texture2d<float> map0, texture2d<float> map1, texture2d<float> map2, texture2d<float> map3,
    texture2d<float> map4, texture2d<float> map5, texture2d<float> map6, texture2d<float> map7,
    sampler sampler0, sampler sampler1, sampler sampler2, sampler sampler3,
    sampler sampler4, sampler sampler5, sampler sampler6, sampler sampler7,
    sampler min0, sampler min1, sampler min2, sampler min3,
    sampler min4, sampler min5, sampler min6, sampler min7
) {
    auto inv = u.map_sizes[map].zw;
    auto uv = float2(st) / 128.0 * inv;
    auto bias = shr(shl(u.z_offset[1u + map / 4u], 24u - (map % 4u) * 8u), 24u);
    auto divisor = float2(shl(uint2(1u), shifts));
    auto mode = uint(u.coord_sizes[map].z);
    auto fixed_lod = (u.control.x & shl(256u, map)) != 0u;
    auto lod = fixed_lod ? 0 : lod16(source.dx, source.dy, divisor, u.fog_params.z, bias, mode);
    float4 texel = float4(0.0);
    switch (map) {
        // MAP_CASES
        default: { return int4(255); }
    }
    return float_to_int4(rint(texel * 255.0));
}

static int wrap_axis(int v, uint mode) {
    if (mode == 0u) { return v; }
    if (mode == 6u) { return 0; }
    return v & (shr(65536, mode) - 1);
}

static int2 stage_coord(uint word, int2 base, int2 previous, int3 sample, constant Uniforms& u) {
    auto coord = int2(wrap_axis(base.x, (word >> 4u) & 7u), wrap_axis(base.y, (word >> 7u) & 7u));
    auto matrix = (word >> 11u) & 3u;
    if (matrix != 0u) {
        auto fmt = (word >> 18u) & 3u;
        auto mask = int4(255, 31, 15, 7)[fmt];
        auto bias = select(1, -128, fmt == 0u);
        auto flags = uint3(word >> 20u) & uint3(1u, 2u, 4u);
        auto ind = (sample & int3(mask)) + select(int3(0), int3(bias), flags != uint3(0u));
        auto row = (matrix - 1u) * 2u;
        auto s = u.matrices[row];
        auto kind = (word >> 13u) & 3u;
        int2 delta = int2(0);
        if (kind == 0u) {
            delta = shr(int2(idot(s.xyz, ind), idot(u.matrices[row + 1u].xyz, ind)), uint2(3u));
        } else {
            delta = shr(imul(base, ind[kind - 1u]), uint2(8u));
        }
        if (s.w < 0) { coord = iadd(coord, shr(delta, uint2(0u - uint(s.w)))); }
        else if (s.w < 24) { coord = iadd(coord, shl(delta, uint2(uint(s.w)))); }
    }
    if ((word & 1024u) != 0u) { coord = iadd(coord, previous); }
    return coord24(coord);
}

static int4 swizzle(int4 c, uint swap) {
    return int4(c[swap & 3u], c[(swap >> 2u) & 3u], c[(swap >> 4u) & 3u], c[swap >> 6u]);
}

static int konst(uint k, constant Uniforms& u) {
    if (k >= 16u) { return u.constants[k & 3u][(k - 16u) >> 2u]; }
    if (k >= 8u) { return 0; }
    constexpr int values[8] = {255, 223, 191, 159, 128, 96, 64, 32};
    return values[k];
}

static int3 constant_colour(uint k, constant Uniforms& u) {
    if (k >= 12u && k < 16u) { return u.constants[k - 12u].rgb; }
    return int3(konst(k, u));
}

// The alpha comparison for packed modes reads the colour operands, even
// when the colour operation is ordinary arithmetic.
static int4 combine(int4 a, int4 b, int4 c, int4 d, uint op) {
    auto bias = (op >> 16u) & 3u;
    auto subtract = (op & 0x40000u) != 0u;
    auto scale = (op >> 20u) & 3u;
    int4 value = int4(0);
    if (bias == 3u) {
        auto test = select(a > b, a == b, subtract);
        if (scale != 3u) {
            auto weights = int3(1, select(0, 256, scale >= 1u), select(0, 65536, scale == 2u));
            auto x = idot(a.rgb, weights);
            auto y = idot(b.rgb, weights);
            test = bool4(select(x > y, x == y, subtract));
        }
        value = d + select(int4(0), c, test);
    } else {
        auto factor = c + shr(c, uint4(7u));
        auto t = a * (int4(256) - factor) + b * factor;
        auto offset = int4(0, 128, -128, 0)[bias];
        auto shift = uint4(select(scale, 0u, scale == 3u));
        auto rounding = select(select(128, 127, subtract), 0, scale == 3u);
        auto term = shr(shl(t, shift) + int4(rounding), uint4(8u));
        value = shl(d + int4(offset), shift) + select(term, -term, subtract);
        if (scale == 3u) { value = shr(value, uint4(1u)); }
    }
    if ((op & 0x80000u) != 0u) { return clamp(value, int4(0), int4(255)); }
    return clamp(value, int4(-1024), int4(1023));
}

static bool alpha_compare(int a, int ref_value, uint op) {
    auto relation = select(select(4u, 2u, a == ref_value), 1u, a < ref_value);
    return (op & relation) != 0u;
}

static int4 fogged(int4 pixel, int z, uint mode, constant Uniforms& u) {
    auto kind = mode & 7u;
    if (kind == 0u) { return pixel; }
    auto fog_a = zero_nan(u.fog_params.x);
    auto fog_c = zero_nan(u.fog_params.y);
    auto eye_z = 1.0;
    if ((mode & 8u) != 0u) {
        eye_z = fog_a * float(z) / 16777215.0;
    } else {
        auto denominator = u.fog_z.x - shr(z, uint(u.fog_z.y));
        if (denominator != 0) { eye_z = fog_a * 16777215.0 / float(denominator); }
    }
    auto f = clamp(zero_nan(eye_z - fog_c), 0.0, 1.0);
    auto amount = f;
    switch (kind) {
        case 4u: { amount = 1.0 - exp2(-8.0 * f); break; }
        case 5u: { amount = 1.0 - exp2(-8.0 * f * f); break; }
        case 6u: { amount = exp2(-8.0 * (1.0 - f)); break; }
        case 7u: { amount = exp2(-8.0 * (1.0 - f) * (1.0 - f)); break; }
        default: { break; }
    }
    auto factor = float_to_int(floor(256.0 * zero_nan(amount)));
    return int4(shr(pixel.rgb * (256 - factor) + u.fog_colour.rgb * factor, uint3(8u)), pixel.a);
}

struct FragmentOut {
    float4 colour [[color(0)]];
    float depth [[depth(any)]];
};

static FragmentOut shade(
    VertexOut in, float depth, bool alpha_pass,
    constant Uniforms& u,
    texture2d<float> map0, texture2d<float> map1, texture2d<float> map2, texture2d<float> map3,
    texture2d<float> map4, texture2d<float> map5, texture2d<float> map6, texture2d<float> map7,
    sampler sampler0, sampler sampler1, sampler sampler2, sampler sampler3,
    sampler sampler4, sampler sampler5, sampler sampler6, sampler sampler7,
    sampler min0, sampler min1, sampler min2, sampler min3,
    sampler min4, sampler min5, sampler min6, sampler min7
) {
    Coord coords[9] = {};
    // COORDS
    int3 indirect[5] = {};
    for (uint i = 0u; i < 4u; i++) {
        auto s = u.indirect[i];
        if (s != 0u) {
            auto source = coords[(s >> 4u) & 15u];
            auto shift = uint2((s >> 8u) & 15u, (s >> 12u) & 15u);
            indirect[i] = lookup((s >> 1u) & 7u, shr(source.st, shift), source, shift, u, map0, map1, map2, map3, map4, map5, map6, map7, sampler0, sampler1, sampler2, sampler3, sampler4, sampler5, sampler6, sampler7, min0, min1, min2, min3, min4, min5, min6, min7).abg;
        }
    }
    int4 colours[2] = {float_to_int4(floor(in.raster0)), float_to_int4(floor(in.raster1))};
    int4 reg[4] = {u.colours[0], u.colours[1], u.colours[2], u.colours[3]};
    int4 result = int4(0);
    int2 coord = int2(0);
    int4 texel = int4(0);
    for (uint i = 0u; i < (u.control.x & 255u); i++) {
        auto inst = u.stages[i];
        auto source = coords[inst.z & 15u];
        coord = stage_coord(inst.z, source.st, coord, indirect[(inst.z >> 15u) & 7u], u);
        auto map = inst.w & 15u;
        texel = int4(255);
        if (map < 8u) { texel = lookup(map, coord, source, uint2(0u), u, map0, map1, map2, map3, map4, map5, map6, map7, sampler0, sampler1, sampler2, sampler3, sampler4, sampler5, sampler6, sampler7, min0, min1, min2, min3, min4, min5, min6, min7); }
        auto texture = swizzle(texel, inst.x >> 24u);
        auto channel = (inst.w >> 4u) & 7u;
        auto raster = int4(0);
        if (channel < 2u) {
            raster = swizzle(colours[channel] & int4(255), inst.y >> 24u);
        } else if (channel == 5u || channel == 6u) {
            auto component = (inst.w >> 19u) & 3u;
            if (component != 0u) {
                auto bump = indirect[(inst.w >> 17u) & 3u][component - 1u] & int(inst.w >> 21u);
                raster = int4(select(bump, bump | shr(bump, 5u), channel == 6u));
            }
        }
        auto k = int4(constant_colour((inst.w >> 7u) & 31u, u), konst((inst.w >> 12u) & 31u, u));
        int4 values[8] = {reg[0], reg[1], reg[2], reg[3], texture, raster, k, int4(0)};
        int4 args[4];
        for (uint j = 0u; j < 4u; j++) {
            auto sel = (inst.x >> (12u - 4u * j)) & 15u;
            auto a = (inst.y >> (13u - 3u * j)) & 7u;
            auto v = values[sel >> 1u];
            auto rgb = select(v.rgb, v.aaa, (sel & 1u) != 0u);
            if (sel == 12u) { rgb = int3(255); }
            if (sel == 13u) { rgb = int3(128); }
            if (sel == 14u) { rgb = k.rgb; }
            args[j] = int4(rgb, values[a].a) & int4(select(255, -1, j == 3u));
        }
        auto rgb = combine(args[0], args[1], args[2], args[3], inst.x).rgb;
        auto alpha = combine(args[0], args[1], args[2], args[3], inst.y).a;
        auto cd = (inst.x >> 22u) & 3u;
        auto ad = (inst.y >> 22u) & 3u;
        reg[cd] = int4(rgb, reg[cd].a);
        reg[ad] = int4(reg[ad].rgb, alpha);
        result = int4(rgb, alpha) & int4(255);
    }
    auto test = u.control.y;
    auto a = alpha_compare(result.a, u.alpha_refs.x, test & 7u);
    auto b = alpha_compare(result.a, u.alpha_refs.y, (test >> 3u) & 7u);
    bool outcomes[4] = {a && b, a || b, a != b, a == b};
    if (!outcomes[(test >> 6u) & 3u]) { discard_fragment(); }
    auto mode = u.control.z;
    auto z = min(0xffffff, float_to_int(clamp(depth, 0.0, 1.0) * 16777215.0 + 0.5));
    if ((mode >> 6u) != 0u) {
        auto zs = int3(texel.a, shl(texel.a, 8u) | texel.r, shl(texel.r, 16u) | (shl(texel.g, 8u)) | texel.b);
        z = (zs[(mode >> 4u) & 3u] + u.z_offset.x + select(0, z, (mode >> 6u) == 1u)) & 0xffffff;
    }
    auto pixel = fogged(result, z, mode, u);
    auto flags = select(u.control.w, 18u, alpha_pass);
    if ((flags & 256u) != 0u) { pixel = int4(int(flags >> 9u)); }
    else if ((flags & 128u) != 0u) { pixel = int4(255) - pixel; }
    if ((flags & 16u) != 0u) { pixel.a = u.alpha_refs.z; }
    switch (flags & 15u) {
        case 0u: { break; }
        case 2u: {
            pixel = (pixel & int4(252)) | shr(pixel, uint4(6u));
            break;
        }
        case 3u: {
            pixel = (pixel & int4(248, 252, 248, 0)) | shr(pixel, uint4(5u, 6u, 5u, 0u));
            pixel.a = 255;
            break;
        }
        default: { pixel.a = 255; break; }
    }
    if ((flags & 64u) != 0u) { z = shl(pixel.r, 16u) | shl(pixel.g, 8u) | pixel.b; }
    else if ((flags & 32u) != 0u) { z &= 0xffff00; }
    FragmentOut out;
    out.colour = float4(pixel) / 255.0;
    out.depth = normalize_depth(z);
    return out;
}

fragment float4 fs_main(
    VertexOut in [[stage_in]],
    constant Uniforms& u [[buffer(0)]],
    texture2d<float> map0 [[texture(0)]], sampler sampler0 [[sampler(0)]], sampler min0 [[sampler(8)]],
    texture2d<float> map1 [[texture(1)]], sampler sampler1 [[sampler(1)]], sampler min1 [[sampler(9)]],
    texture2d<float> map2 [[texture(2)]], sampler sampler2 [[sampler(2)]], sampler min2 [[sampler(10)]],
    texture2d<float> map3 [[texture(3)]], sampler sampler3 [[sampler(3)]], sampler min3 [[sampler(11)]],
    texture2d<float> map4 [[texture(4)]], sampler sampler4 [[sampler(4)]], sampler min4 [[sampler(12)]],
    texture2d<float> map5 [[texture(5)]], sampler sampler5 [[sampler(5)]], sampler min5 [[sampler(13)]],
    texture2d<float> map6 [[texture(6)]], sampler sampler6 [[sampler(6)]], sampler min6 [[sampler(14)]],
    texture2d<float> map7 [[texture(7)]], sampler sampler7 [[sampler(7)]], sampler min7 [[sampler(15)]]
) {
    return shade(in, in.position.z, false, u, map0, map1, map2, map3, map4, map5, map6, map7, sampler0, sampler1, sampler2, sampler3, sampler4, sampler5, sampler6, sampler7, min0, min1, min2, min3, min4, min5, min6, min7).colour;
}
fragment float4 fs_alpha(
    VertexOut in [[stage_in]],
    constant Uniforms& u [[buffer(0)]],
    texture2d<float> map0 [[texture(0)]], sampler sampler0 [[sampler(0)]], sampler min0 [[sampler(8)]],
    texture2d<float> map1 [[texture(1)]], sampler sampler1 [[sampler(1)]], sampler min1 [[sampler(9)]],
    texture2d<float> map2 [[texture(2)]], sampler sampler2 [[sampler(2)]], sampler min2 [[sampler(10)]],
    texture2d<float> map3 [[texture(3)]], sampler sampler3 [[sampler(3)]], sampler min3 [[sampler(11)]],
    texture2d<float> map4 [[texture(4)]], sampler sampler4 [[sampler(4)]], sampler min4 [[sampler(12)]],
    texture2d<float> map5 [[texture(5)]], sampler sampler5 [[sampler(5)]], sampler min5 [[sampler(13)]],
    texture2d<float> map6 [[texture(6)]], sampler sampler6 [[sampler(6)]], sampler min6 [[sampler(14)]],
    texture2d<float> map7 [[texture(7)]], sampler sampler7 [[sampler(7)]], sampler min7 [[sampler(15)]]
) {
    return shade(in, in.position.z, true, u, map0, map1, map2, map3, map4, map5, map6, map7, sampler0, sampler1, sampler2, sampler3, sampler4, sampler5, sampler6, sampler7, min0, min1, min2, min3, min4, min5, min6, min7).colour;
}
fragment FragmentOut fs_depth(
    VertexOut in [[stage_in]],
    constant Uniforms& u [[buffer(0)]],
    texture2d<float> map0 [[texture(0)]], sampler sampler0 [[sampler(0)]], sampler min0 [[sampler(8)]],
    texture2d<float> map1 [[texture(1)]], sampler sampler1 [[sampler(1)]], sampler min1 [[sampler(9)]],
    texture2d<float> map2 [[texture(2)]], sampler sampler2 [[sampler(2)]], sampler min2 [[sampler(10)]],
    texture2d<float> map3 [[texture(3)]], sampler sampler3 [[sampler(3)]], sampler min3 [[sampler(11)]],
    texture2d<float> map4 [[texture(4)]], sampler sampler4 [[sampler(4)]], sampler min4 [[sampler(12)]],
    texture2d<float> map5 [[texture(5)]], sampler sampler5 [[sampler(5)]], sampler min5 [[sampler(13)]],
    texture2d<float> map6 [[texture(6)]], sampler sampler6 [[sampler(6)]], sampler min6 [[sampler(14)]],
    texture2d<float> map7 [[texture(7)]], sampler sampler7 [[sampler(7)]], sampler min7 [[sampler(15)]]
) {
    return shade(in, in.position.z, false, u, map0, map1, map2, map3, map4, map5, map6, map7, sampler0, sampler1, sampler2, sampler3, sampler4, sampler5, sampler6, sampler7, min0, min1, min2, min3, min4, min5, min6, min7);
}
fragment FragmentOut fs_alpha_depth(
    VertexOut in [[stage_in]],
    constant Uniforms& u [[buffer(0)]],
    texture2d<float> map0 [[texture(0)]], sampler sampler0 [[sampler(0)]], sampler min0 [[sampler(8)]],
    texture2d<float> map1 [[texture(1)]], sampler sampler1 [[sampler(1)]], sampler min1 [[sampler(9)]],
    texture2d<float> map2 [[texture(2)]], sampler sampler2 [[sampler(2)]], sampler min2 [[sampler(10)]],
    texture2d<float> map3 [[texture(3)]], sampler sampler3 [[sampler(3)]], sampler min3 [[sampler(11)]],
    texture2d<float> map4 [[texture(4)]], sampler sampler4 [[sampler(4)]], sampler min4 [[sampler(12)]],
    texture2d<float> map5 [[texture(5)]], sampler sampler5 [[sampler(5)]], sampler min5 [[sampler(13)]],
    texture2d<float> map6 [[texture(6)]], sampler sampler6 [[sampler(6)]], sampler min6 [[sampler(14)]],
    texture2d<float> map7 [[texture(7)]], sampler sampler7 [[sampler(7)]], sampler min7 [[sampler(15)]]
) {
    return shade(in, in.position.z, true, u, map0, map1, map2, map3, map4, map5, map6, map7, sampler0, sampler1, sampler2, sampler3, sampler4, sampler5, sampler6, sampler7, min0, min1, min2, min3, min4, min5, min6, min7);
}
fragment float4 fs_early(
    VertexOut in [[stage_in]],
    constant Uniforms& u [[buffer(0)]],
    texture2d<float> map0 [[texture(0)]], sampler sampler0 [[sampler(0)]], sampler min0 [[sampler(8)]],
    texture2d<float> map1 [[texture(1)]], sampler sampler1 [[sampler(1)]], sampler min1 [[sampler(9)]],
    texture2d<float> map2 [[texture(2)]], sampler sampler2 [[sampler(2)]], sampler min2 [[sampler(10)]],
    texture2d<float> map3 [[texture(3)]], sampler sampler3 [[sampler(3)]], sampler min3 [[sampler(11)]],
    texture2d<float> map4 [[texture(4)]], sampler sampler4 [[sampler(4)]], sampler min4 [[sampler(12)]],
    texture2d<float> map5 [[texture(5)]], sampler sampler5 [[sampler(5)]], sampler min5 [[sampler(13)]],
    texture2d<float> map6 [[texture(6)]], sampler sampler6 [[sampler(6)]], sampler min6 [[sampler(14)]],
    texture2d<float> map7 [[texture(7)]], sampler sampler7 [[sampler(7)]], sampler min7 [[sampler(15)]]
) {
    return float4(0.0);
}
fragment FragmentOut fs_early_depth(
    VertexOut in [[stage_in]],
    constant Uniforms& u [[buffer(0)]],
    texture2d<float> map0 [[texture(0)]], sampler sampler0 [[sampler(0)]], sampler min0 [[sampler(8)]],
    texture2d<float> map1 [[texture(1)]], sampler sampler1 [[sampler(1)]], sampler min1 [[sampler(9)]],
    texture2d<float> map2 [[texture(2)]], sampler sampler2 [[sampler(2)]], sampler min2 [[sampler(10)]],
    texture2d<float> map3 [[texture(3)]], sampler sampler3 [[sampler(3)]], sampler min3 [[sampler(11)]],
    texture2d<float> map4 [[texture(4)]], sampler sampler4 [[sampler(4)]], sampler min4 [[sampler(12)]],
    texture2d<float> map5 [[texture(5)]], sampler sampler5 [[sampler(5)]], sampler min5 [[sampler(13)]],
    texture2d<float> map6 [[texture(6)]], sampler sampler6 [[sampler(6)]], sampler min6 [[sampler(14)]],
    texture2d<float> map7 [[texture(7)]], sampler sampler7 [[sampler(7)]], sampler min7 [[sampler(15)]]
) {
    auto z = min(0xffffff, float_to_int(clamp(in.position.z, 0.0, 1.0) * 16777215.0 + 0.5));
    FragmentOut out;
    out.colour = float4(0.0);
    out.depth = normalize_depth(z & 0xffff00);
    return out;
}
