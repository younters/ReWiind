// The conversions of half floats that a compiler calls where the processor has none. WebAssembly has none, and Debian's
// clang comes without the library that has them. Weak, so that a compiler with its own keeps those.
#include <stdint.h>

__attribute__((weak, used)) float __extendhfsf2(uint16_t half) {
    uint32_t sign = (uint32_t)(half & 0x8000) << 16, exponent = (half >> 10) & 31, fraction = half & 1023, bits;
    if (exponent == 31) {
        bits = 0x7f800000 | fraction << 13 | (fraction ? 0x400000 : 0);
    } else if (exponent) {
        bits = (exponent + 112) << 23 | fraction << 13;
    } else if (fraction) {
        uint32_t shift = (uint32_t)__builtin_clz(fraction) - 21;
        bits = (113 - shift) << 23 | ((fraction << shift) & 1023) << 13;
    } else {
        bits = 0;
    }
    bits |= sign;
    float out;
    __builtin_memcpy(&out, &bits, 4);
    return out;
}

// To the nearest, and to the even one of two as near.
__attribute__((weak, used)) uint16_t __truncsfhf2(float value) {
    uint32_t bits;
    __builtin_memcpy(&bits, &value, 4);
    uint32_t sign = bits >> 16 & 0x8000, rest = bits & 0x7fffffff, out, lost, middle;
    if (rest > 0x7f800000) return (uint16_t)(sign | 0x7e00 | (rest >> 13 & 511));
    if (rest >= 0x47800000) return (uint16_t)(sign | 0x7c00);
    if (rest >= 0x38800000) {
        out = (rest - 0x38000000) >> 13;
        lost = rest & 0x1fff;
        middle = 0x1000;
    } else {
        uint32_t shift = 126 - (rest >> 23), whole = (rest & 0x7fffff) | 0x800000;
        if (shift > 24) return (uint16_t)sign;
        out = whole >> shift;
        lost = whole & ((1u << shift) - 1);
        middle = 1u << (shift - 1);
    }
    if (lost > middle || (lost == middle && (out & 1))) out++;
    return (uint16_t)(sign | out);
}
