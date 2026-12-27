use super::{FI, FR, FloatOp, Precision, XX, fast_reciprocal_sqrt};

const SIGN: u64 = 1 << 63;
const SINGLE_HALF: u64 = 1 << (52 - 24);
const SINGLE_TAIL: u64 = (SINGLE_HALF << 1) - 1;

// A wide sum can be at most half a wide ulp away from the exact sum.
// For an interior normal single, only a wide midpoint can round differently.
#[inline(always)]
fn can_round_paired_sum(subtract: bool, sum: f64, single: f32, a: f64, b: f64) -> bool {
    let single = single.to_bits();
    let exponent = (single >> 23) & 0xff;
    let (a, b) = (a.to_bits(), b.to_bits());
    if (2..254).contains(&exponent) {
        // Two 24-bit significands sum exactly in f64 when their exponents differ by
        // at most 28. At a larger separation, the smaller operand cannot reach even
        // the closest single midpoint, a distance of at least 2^-25 of the binade.
        return sum.to_bits() & SINGLE_TAIL != SINGLE_HALF || (a | b) & SINGLE_TAIL == 0;
    }
    // A rounded zero could be an underflow. Require exact cancellation or two zeros.
    let cancel = if subtract { 0 } else { SIGN };
    single << 1 == 0 && (a ^ b == cancel || (a | b) << 1 == 0)
}

/// Round both lanes before committing either destination. FPSCR is handled by the caller.
#[inline(always)]
pub(super) fn paired_sum_dead(subtract: bool, a: [u64; 2], b: [u64; 2]) -> Option<[u64; 2]> {
    let [a0, a1] = a.map(f64::from_bits);
    let [b0, b1] = b.map(f64::from_bits);
    let [sum0, sum1] = if subtract {
        [a0 - b0, a1 - b1]
    } else {
        [a0 + b0, a1 + b1]
    };
    let [single0, single1] = [sum0 as f32, sum1 as f32];
    if can_round_paired_sum(subtract, sum0, single0, a0, b0)
        & can_round_paired_sum(subtract, sum1, single1, a1, b1)
    {
        Some([f64::from(single0).to_bits(), f64::from(single1).to_bits()])
    } else {
        None
    }
}

// Keep every nonzero input between 2^-450 and 2^451 in magnitude.
// For sums, products, and fused operations, each term is a multiple of
// 2^-1004 or larger. For division, quotient*divisor is on the scale of the
// dividend, and its low bit is also well within the normal range. This
// keeps both the result and the residual computations away from f64
// overflow and underflow. Reject unusual exponents by their bits so host
// handling of subnormals cannot affect the guard.
#[inline(always)]
fn safe_operand(bits: u64) -> bool {
    let exponent = ((bits & !SIGN) >> 52) as u32;
    exponent.wrapping_sub(1023 - 450) <= 900 || bits & !SIGN == 0
}

// At these exponent limits all inputs are multiples of 2^-1022, and the sum
// of the two largest magnitudes is still representable. Both the sum and its
// residual are therefore normal or zero.
#[inline(always)]
fn safe_add_operand(bits: u64) -> bool {
    let exponent = ((bits & !SIGN) >> 52) as u32;
    (53..=2045).contains(&exponent) || bits & !SIGN == 0
}

// FastTwoSum. With the larger operand first, the two terms represent
// the exact sum even when the rounded sum loses part of the smaller term.
#[inline(always)]
fn sum(a: f64, b: f64) -> (f64, f64) {
    let rounded = a + b;
    (rounded, sum_tail(a, b, rounded))
}

#[inline(always)]
fn sum_tail(a: f64, b: f64, rounded: f64) -> f64 {
    let (large, small) = if a.abs() >= b.abs() { (a, b) } else { (b, a) };
    small - (rounded - large)
}

#[inline(always)]
fn fused_residual(a: f64, b: f64, c: f64, rounded: f64) -> Option<f64> {
    let product = a * c;
    if (a.to_bits() | c.to_bits()) & SINGLE_TAIL == 0 {
        return Some(sum_tail(product, b, rounded));
    }
    let product_tail = a.mul_add(c, -product);
    let (head, sum_tail) = sum(product, b);
    // Only the sign of the exact residual is needed. If the sum of its
    // two tails is nonzero, the exponent guard keeps it from rounding to zero.
    if head == rounded {
        Some(product_tail + sum_tail)
    } else if sum_tail == 0. {
        Some(sum(head, product_tail).1)
    } else {
        // The difference must be exact before it can be compared to the
        // two tails. Sterbenz's lemma guarantees that for this ratio.
        if head.is_sign_negative() != rounded.is_sign_negative()
            || head.abs() < rounded.abs() * 0.5
            || head.abs() * 0.5 > rounded.abs()
        {
            return None;
        }
        let difference = rounded - head;
        let (tail, remainder) = sum(product_tail, sum_tail);
        Some(if tail == difference {
            remainder
        } else {
            tail - difference
        })
    }
}

#[inline(always)]
pub(super) fn arithmetic<const DEAD_FLAGS: bool>(
    op: FloatOp,
    operands: [u64; 3],
    precision: Precision,
) -> Option<(u64, u32, u32)> {
    if op == FloatOp::Reciprocal {
        // The reference computes 1/b like a division, then drops XX and leaves FR
        // and FI zero. A native result is normal, so XX is its only possible cause.
        let quotient = quotient_or_product::<DEAD_FLAGS>(
            FloatOp::Div,
            [1f64.to_bits(), operands[1], 0],
            precision,
        );
        return quotient.map(|(bits, _, _)| (bits, 0, 0));
    }
    if op == FloatOp::ReciprocalSqrt {
        // A positive normal input raises nothing, and the estimate leaves FR and FI zero.
        // Its binary64 result is normal; a single one must be too, for `result_class`.
        let bits = fast_reciprocal_sqrt(operands[1], precision)?;
        let exponent = bits >> 52;
        return (precision == Precision::Double || (1023 - 126..=1023 + 127).contains(&exponent))
            .then_some((bits, 0, 0));
    }
    quotient_or_product::<DEAD_FLAGS>(op, operands, precision)
}

#[inline(always)]
fn quotient_or_product<const DEAD_FLAGS: bool>(
    op: FloatOp,
    [a, b, c]: [u64; 3],
    precision: Precision,
) -> Option<(u64, u32, u32)> {
    use FloatOp::*;
    let af = f64::from_bits(a);
    let cf = f64::from_bits(c);
    let addend = if matches!(op, Sub | Msub | Nmsub) {
        b ^ SIGN
    } else {
        b
    };
    let bf = f64::from_bits(addend);
    let paired_sum = precision == Precision::Pair && matches!(op, Add | Sub);
    let safe_sum = || safe_add_operand(a) && safe_add_operand(b);
    let value = match op {
        // For paired sums, defer the operand guard until we need to prove
        // exact zero or calculate the residual. A normal single result with
        // nonzero discarded bits away from a midpoint already decides rounding
        // and FR: the error of the wide sum is at most half a wide ulp.
        Add | Sub if paired_sum || safe_sum() => af + bf,
        // For single precision, a normal f32 result already bounds the f64
        // product near the f32 exponent range. The exact product has at most
        // 106 significant bits, so its f64 rounding residual is normal or zero.
        Mul if precision != Precision::Double || safe_operand(a) && safe_operand(c) => af * cf,
        Div if safe_operand(a) && safe_operand(b) && b & !SIGN != 0 => af / bf,
        Madd | Msub | Nmadd | Nmsub if safe_operand(a) && safe_operand(b) && safe_operand(c) => {
            if (a | c) & SINGLE_TAIL == 0 {
                af * cf + bf
            } else {
                af.mul_add(cf, bf)
            }
        }
        // Rounding has no residual operation to protect. All normal f64
        // inputs and signed zeros are safe; the f32 result is checked below.
        Round if bf.is_normal() || b & !SIGN == 0 => bf,
        _ => return None,
    };
    let negate = if matches!(op, Nmadd | Nmsub) { SIGN } else { 0 };
    if (DEAD_FLAGS || precision == Precision::Double) && value == 0. {
        if paired_sum && !safe_sum() {
            return None;
        }
        return zero_result(op, value, a, addend, c);
    }
    let mut rounded = value;
    let mut halfway = false;
    if precision != Precision::Double {
        let single = value as f32;
        let exponent = (single.to_bits() >> 23) & 0xff;
        if DEAD_FLAGS {
            let halfway = value.to_bits() & SINGLE_TAIL == SINGLE_HALF;
            return ((2..254).contains(&exponent) && !halfway).then_some((
                f64::from(single).to_bits() ^ negate,
                0,
                0,
            ));
        }
        // Leave both ends of the normal range to the reference so
        // rounding across either boundary uses its exception rules.
        if !(2..254).contains(&exponent)
            && !(op == Round
                && (f64::from(f32::MIN_POSITIVE)..=f64::from(f32::MAX)).contains(&value.abs()))
        {
            if paired_sum && !safe_sum() {
                return None;
            }
            return zero_result(op, value, a, addend, c);
        }

        rounded = f64::from(single);
        let discarded = value.to_bits() & SINGLE_TAIL;
        halfway = discarded == SINGLE_HALF;
        // When the discarded bits are neither zero nor a midpoint, they
        // determine both rounding and FR regardless of the f64 residual.
        if discarded & (SINGLE_HALF - 1) != 0 {
            return Some(inexact(rounded, negate, discarded > SINGLE_HALF));
        }
        // Two significands with at most 24 bits multiply exactly in f64
        // within the exponent guard. No residual can move a midpoint.
        let exact_wide = op == Round || (op == Mul && (a | c) & SINGLE_TAIL == 0);
        if exact_wide {
            return Some(if halfway {
                inexact(rounded, negate, rounded.abs() > value.abs())
            } else {
                (rounded.to_bits() ^ negate, 0, 0)
            });
        }
    }
    if DEAD_FLAGS {
        // The operand checks bound every nonzero double result to the normal range.
        return Some((value.to_bits() ^ negate, 0, 0));
    }
    let tail = match op {
        Add | Sub => {
            if paired_sum && !safe_sum() {
                return None;
            }
            sum_tail(af, bf, value)
        }
        Mul => {
            if (a | c) & SINGLE_TAIL == 0 {
                0.0
            } else {
                af.mul_add(cf, -value)
            }
        }
        // a - value*b has the sign of the quotient residual times b.
        Div => (-value).mul_add(bf, af) * bf.signum(),
        Madd | Msub | Nmadd | Nmsub => fused_residual(af, bf, cf, value)?,
        Round => 0.,
        _ => unreachable!(),
    };
    if halfway {
        if tail != 0. {
            // The f64 approximation landed on a single midpoint. Move one
            // f64 ulp toward the exact result to round on the correct side.
            let bits = value.to_bits();
            let toward_larger_magnitude = tail.is_sign_negative() == value.is_sign_negative();
            let adjacent = if toward_larger_magnitude {
                bits + 1
            } else {
                bits - 1
            };
            rounded = f64::from(f64::from_bits(adjacent) as f32);
        }
        return Some(inexact(rounded, negate, rounded.abs() > value.abs()));
    }
    if tail == 0. {
        Some((rounded.to_bits() ^ negate, 0, 0))
    } else {
        Some(inexact(
            rounded,
            negate,
            tail.is_sign_negative() != value.is_sign_negative(),
        ))
    }
}

// The operand guards keep nonzero results above the f64 subnormal range,
// except for single products. Check the operands before accepting a zero product.
#[inline(always)]
fn zero_result(op: FloatOp, value: f64, a: u64, addend: u64, c: u64) -> Option<(u64, u32, u32)> {
    if value != 0. || op == FloatOp::Mul && (a & !SIGN != 0 && c & !SIGN != 0) {
        return None;
    }
    if matches!(op, FloatOp::Nmadd | FloatOp::Nmsub) {
        // Compute the pre-negation sign explicitly so cancellation gives -0.
        let negative_sum = (a & !SIGN == 0 || c & !SIGN == 0)
            && addend & !SIGN == 0
            && (a ^ c) & addend & SIGN != 0;
        Some((if negative_sum { 0 } else { SIGN }, 0, 0))
    } else {
        Some((value.to_bits(), 0, 0))
    }
}

/// Native arithmetic only accepts normal results and exact signed zeros.
#[inline(always)]
pub(super) fn result_class(bits: u64) -> u32 {
    let sign = (bits >> 63) as u32;
    if bits << 1 == 0 {
        2 | (sign << 4)
    } else {
        4 << sign
    }
}

// The wide toward-zero result with its sticky low bit preserves the
// exact result's ordering relative to any f64 or f32 candidate. That
// makes the residual's magnitude direction equivalent to the Quad FR test.
#[inline(always)]
fn inexact(rounded: f64, negate: u64, away_from_zero: bool) -> (u64, u32, u32) {
    (
        rounded.to_bits() ^ negate,
        XX,
        FI | if away_from_zero { FR } else { 0 },
    )
}

#[cfg(test)]
#[test]
fn round_normal_range_edges_match_reference() {
    let min = f64::from(f32::MIN_POSITIVE).to_bits();
    let max = f64::from(f32::MAX).to_bits();
    for bits in [min, min + 1, max - 1, max] {
        for sign in [0, SIGN] {
            for precision in [Precision::Single, Precision::Pair, Precision::Double] {
                let operands = [0, bits | sign, 0];
                assert_eq!(
                    arithmetic::<false>(FloatOp::Round, operands, precision),
                    Some(super::arithmetic(
                        FloatOp::Round,
                        operands,
                        precision,
                        super::Rounding::NearestTiesToEven,
                        0,
                    )),
                );
            }
        }
    }
}
