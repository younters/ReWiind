//! The same value of `L` vertices at once. Each operation is the scalar operation applied to
//! every lane on its own, with the same operands in the same order, so each lane's result has
//! the bits the scalar code gives for that vertex. With four lanes the compiler keeps a value
//! in one vector register and does the four vertices' operations as one instruction.

use std::ops::{Add, Div, Mul, Sub};

/// One `f32` per lane, aligned so that four lanes load and store as one vector register.
#[derive(Clone, Copy, Debug)]
#[repr(align(16))]
pub(crate) struct F<const L: usize>(pub(crate) [f32; L]);

/// One condition per lane, as every bit set or none: the form vector comparisons give and
/// bitwise selects take.
#[derive(Clone, Copy, Debug)]
#[repr(align(16))]
pub(crate) struct Mask<const L: usize>([u32; L]);

impl<const L: usize> Mask<L> {
    #[inline(always)]
    pub(crate) fn get(self, lane: usize) -> bool {
        self.0[lane] != 0
    }
}

impl<const L: usize> F<L> {
    #[inline(always)]
    pub(crate) fn splat(value: f32) -> Self {
        Self([value; L])
    }

    #[inline(always)]
    pub(crate) fn map(self, f: impl Fn(f32) -> f32) -> Self {
        let mut lanes = self.0;
        for lane in &mut lanes {
            *lane = f(*lane);
        }
        Self(lanes)
    }

    #[inline(always)]
    pub(crate) fn zip(self, other: Self, f: impl Fn(f32, f32) -> f32) -> Self {
        let mut lanes = self.0;
        for (lane, other) in lanes.iter_mut().zip(other.0) {
            *lane = f(*lane, other);
        }
        Self(lanes)
    }

    #[inline(always)]
    pub(crate) fn test(self, f: impl Fn(f32) -> bool) -> Mask<L> {
        let mut mask = [0; L];
        for (out, lane) in mask.iter_mut().zip(self.0) {
            *out = if f(lane) { u32::MAX } else { 0 };
        }
        Mask(mask)
    }

    #[inline(always)]
    pub(crate) fn sqrt(self) -> Self {
        self.map(f32::sqrt)
    }

    #[inline(always)]
    pub(crate) fn max(self, other: Self) -> Self {
        self.zip(other, f32::max)
    }

    #[inline(always)]
    pub(crate) fn min(self, other: Self) -> Self {
        self.zip(other, f32::min)
    }

    /// `self` where `mask` holds, else `other`, bit for bit.
    #[inline(always)]
    pub(crate) fn or(self, mask: Mask<L>, other: Self) -> Self {
        let mut lanes = other.0;
        for ((lane, value), keep) in lanes.iter_mut().zip(self.0).zip(mask.0) {
            *lane = f32::from_bits(value.to_bits() & keep | lane.to_bits() & !keep);
        }
        Self(lanes)
    }
}

impl<const L: usize> Mask<L> {
    /// No lane.
    #[inline(always)]
    pub(crate) fn none() -> Self {
        Self([0; L])
    }

    /// `bit` in each lane where the condition holds, else zero.
    #[inline(always)]
    pub(crate) fn bit(self, bit: u32) -> [u32; L] {
        self.0.map(|lane| lane & bit)
    }

    /// Whether any lane holds.
    #[inline(always)]
    pub(crate) fn any(self) -> bool {
        self.0.iter().fold(0, |any, &lane| any | lane) != 0
    }
}

#[inline(always)]
pub(crate) fn or<const L: usize>(a: Mask<L>, b: Mask<L>) -> Mask<L> {
    let mut mask = a;
    for (lane, b) in mask.0.iter_mut().zip(b.0) {
        *lane |= b;
    }
    mask
}

#[inline(always)]
pub(crate) fn not<const L: usize>(a: Mask<L>) -> Mask<L> {
    let mut mask = a;
    for lane in &mut mask.0 {
        *lane = !*lane;
    }
    mask
}

#[inline(always)]
pub(crate) fn and<const L: usize>(a: Mask<L>, b: Mask<L>) -> Mask<L> {
    let mut mask = a;
    for (lane, b) in mask.0.iter_mut().zip(b.0) {
        *lane &= b;
    }
    mask
}

macro_rules! lane_operator {
    ($trait:ident, $method:ident, $op:tt) => {
        impl<const L: usize> $trait for F<L> {
            type Output = Self;

            #[inline(always)]
            fn $method(self, other: Self) -> Self {
                self.zip(other, |a, b| a $op b)
            }
        }
    };
}

lane_operator!(Add, add, +);
lane_operator!(Sub, sub, -);
lane_operator!(Mul, mul, *);
lane_operator!(Div, div, /);

/// A vector of three lane values.
pub(crate) type V3<const L: usize> = [F<L>; 3];

#[inline(always)]
pub(crate) fn dot<const L: usize>(a: V3<L>, b: V3<L>) -> F<L> {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Whether each lane is finite and above zero: the same as `is_finite() && > 0.0`, as two
/// comparisons, which stay in vector registers.
#[inline(always)]
pub(crate) fn positive_finite<const L: usize>(value: F<L>) -> Mask<L> {
    and(value.test(|v| v > 0.0), value.test(|v| v < f32::INFINITY))
}

/// The scalar `normalise` per lane: the unit vector, or zero when the length is zero or not
/// finite.
#[inline(always)]
pub(crate) fn normalise<const L: usize>(v: V3<L>) -> V3<L> {
    let length = dot(v, v).sqrt();
    let usable = positive_finite(length);
    let zero = F::splat(0.0);
    [
        (v[0] / length).or(usable, zero),
        (v[1] / length).or(usable, zero),
        (v[2] / length).or(usable, zero),
    ]
}

/// A 3x4 matrix with each element per lane: the same in every lane for a draw-constant matrix,
/// or each vertex's own.
pub(crate) type Matrix4<const L: usize> = [[F<L>; 4]; 3];
pub(crate) type Matrix3<const L: usize> = [[F<L>; 3]; 3];

#[inline(always)]
pub(crate) fn splat_matrix<const L: usize, const N: usize>(rows: &[[f32; N]; 3]) -> [[F<L>; N]; 3] {
    let row = |row: &[f32; N]| row.map(F::splat);
    [row(&rows[0]), row(&rows[1]), row(&rows[2])]
}

/// Builds a per-lane matrix from each lane's rows.
#[inline(always)]
pub(crate) fn gather_matrix<const L: usize, const N: usize>(
    mut rows: impl FnMut(usize) -> [[f32; N]; 3],
) -> [[F<L>; N]; 3] {
    let mut matrix = [[F::splat(0.0); N]; 3];
    for lane in 0..L {
        let rows = rows(lane);
        for (row, source) in matrix.iter_mut().zip(rows) {
            for (element, value) in row.iter_mut().zip(source) {
                element.0[lane] = value;
            }
        }
    }
    matrix
}

/// The scalar `matrix4` per lane.
#[inline(always)]
pub(crate) fn matrix4<const L: usize>(matrix: &Matrix4<L>, input: [F<L>; 4], stq: bool) -> V3<L> {
    let row = |[a, b, c, d]: [F<L>; 4]| {
        F::splat(0.0) + a * input[0] + b * input[1] + c * input[2] + d * input[3]
    };
    let [s, t, q] = *matrix;
    [row(s), row(t), if stq { row(q) } else { F::splat(1.0) }]
}

/// The scalar `matrix3` per lane.
#[inline(always)]
pub(crate) fn matrix3<const L: usize>(matrix: &Matrix3<L>, input: V3<L>) -> V3<L> {
    let row = |[a, b, c]: [F<L>; 3]| F::splat(0.0) + a * input[0] + b * input[1] + c * input[2];
    [row(matrix[0]), row(matrix[1]), row(matrix[2])]
}

// The fast transform's forms: the same values without the scalar
// transform's operation order. Products are fused into their sums where the host has a fused
// multiply-add instruction (every AArch64 core, x86 with FMA), and a vector is normalised with
// one division. Exact draws never use these.

/// Whether `f32::mul_add` is one instruction here rather than a library call.
const FMA: bool = cfg!(any(target_arch = "aarch64", target_feature = "fma"));

/// `a * b + c` per lane, fused where that is one instruction.
#[inline(always)]
pub(crate) fn fused<const L: usize>(a: F<L>, b: F<L>, c: F<L>) -> F<L> {
    if FMA {
        F(std::array::from_fn(|lane| {
            a.0[lane].mul_add(b.0[lane], c.0[lane])
        }))
    } else {
        a * b + c
    }
}

/// [`dot`], or its fused form when `FAST`.
#[inline(always)]
pub(crate) fn dot_with<const FAST: bool, const L: usize>(a: V3<L>, b: V3<L>) -> F<L> {
    if FAST {
        fused(a[0], b[0], fused(a[1], b[1], a[2] * b[2]))
    } else {
        dot(a, b)
    }
}

/// [`normalise`], or when `FAST` the same unit vector from one division and three products.
#[inline(always)]
pub(crate) fn normalise_with<const FAST: bool, const L: usize>(v: V3<L>) -> V3<L> {
    if !FAST {
        return normalise(v);
    }
    let length = dot_with::<true, L>(v, v).sqrt();
    let usable = positive_finite(length);
    let inverse = F::splat(1.0) / length;
    let zero = F::splat(0.0);
    [
        (v[0] * inverse).or(usable, zero),
        (v[1] * inverse).or(usable, zero),
        (v[2] * inverse).or(usable, zero),
    ]
}

/// [`matrix4`], or when `FAST` its fused form without the leading signed-zero sum.
#[inline(always)]
pub(crate) fn matrix4_with<const FAST: bool, const L: usize>(
    matrix: &Matrix4<L>,
    input: [F<L>; 4],
    stq: bool,
) -> V3<L> {
    if !FAST {
        return matrix4(matrix, input, stq);
    }
    let row = |[a, b, c, d]: [F<L>; 4]| {
        fused(
            a,
            input[0],
            fused(b, input[1], fused(c, input[2], d * input[3])),
        )
    };
    let [s, t, q] = *matrix;
    [row(s), row(t), if stq { row(q) } else { F::splat(1.0) }]
}

/// [`matrix3`], or when `FAST` its fused form without the leading signed-zero sum.
#[inline(always)]
pub(crate) fn matrix3_with<const FAST: bool, const L: usize>(
    matrix: &Matrix3<L>,
    input: V3<L>,
) -> V3<L> {
    if !FAST {
        return matrix3(matrix, input);
    }
    let row = |[a, b, c]: [F<L>; 3]| fused(a, input[0], fused(b, input[1], c * input[2]));
    [row(matrix[0]), row(matrix[1]), row(matrix[2])]
}
