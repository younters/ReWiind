use super::*;
use std::{hint::black_box, time::Instant};

use FloatOp::*;
use Precision::*;

const OPERATIONS: &[(&str, FloatOp, Precision)] = &[
    ("fadd", Add, Double),
    ("fsub", Sub, Double),
    ("fmul", Mul, Double),
    ("fdiv", Div, Double),
    ("fadds", Add, Single),
    ("fsubs", Sub, Single),
    ("fmuls", Mul, Single),
    ("fdivs", Div, Single),
    ("fmadd", Madd, Double),
    ("fmsub", Msub, Double),
    ("fnmadd", Nmadd, Double),
    ("fnmsub", Nmsub, Double),
    ("fmadds", Madd, Single),
    ("fmsubs", Msub, Single),
    ("fnmadds", Nmadd, Single),
    ("fnmsubs", Nmsub, Single),
    ("frsp", Round, Single),
    ("fres", Reciprocal, Single),
    ("frsqrte", ReciprocalSqrt, Double),
    ("fctiw", Convert(false), Double),
    ("fctiwz", Convert(true), Double),
    (
        "fcmpu",
        Compare {
            ordered: false,
            lane: 0,
        },
        Double,
    ),
    (
        "fcmpo",
        Compare {
            ordered: true,
            lane: 0,
        },
        Double,
    ),
    ("fsel", Select, Double),
    ("fneg", Neg, Double),
    ("fabs", Abs, Double),
    ("fmr", Move, Double),
    ("ps_add", Add, Pair),
    ("ps_sub", Sub, Pair),
    ("ps_mul", Mul, Pair),
    ("ps_div", Div, Pair),
    ("ps_res", Reciprocal, Pair),
    ("ps_rsqrte", ReciprocalSqrt, Pair),
    ("ps_madd", Madd, Pair),
    ("ps_msub", Msub, Pair),
    ("ps_nmadd", Nmadd, Pair),
    ("ps_nmsub", Nmsub, Pair),
    ("ps_sum0", Sum(0), Pair),
    ("ps_sum1", Sum(1), Pair),
    ("ps_merge00", Merge(0, 0), Pair),
    ("ps_merge01", Merge(0, 1), Pair),
    ("ps_merge10", Merge(1, 0), Pair),
    ("ps_merge11", Merge(1, 1), Pair),
    ("ps_muls0", MulScalar(0), Pair),
    ("ps_muls1", MulScalar(1), Pair),
    ("ps_madds0", MaddScalar(0), Pair),
    ("ps_madds1", MaddScalar(1), Pair),
];

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn instruction(op: FloatOp, precision: Precision) -> Instruction {
    Instruction {
        op,
        precision,
        dst: 0,
        a: 1,
        b: 2,
        c: 3,
        record: true,
    }
}

fn cpu() -> Cpu {
    let mut cpu = Cpu {
        msr: MSR_FP,
        ..Cpu::default()
    };
    cpu.spr[920] = HID2_PSE;
    cpu
}

#[test]
#[ignore = "run in release for instruction timings"]
fn benchmark() {
    const ITERATIONS: usize = 300_000;
    let mut random = Random(0x5a72_8d26_4613_c9bf);
    let inputs: Vec<[[u64; 2]; 3]> = (0..1024)
        .map(|index| {
            std::array::from_fn(|_| {
                std::array::from_fn(|_| {
                    let value = f64::from(random.next() as i32) / 134_217_728.;
                    // Mix values loaded as singles and values retained at double precision.
                    if index & 3 == 0 {
                        (value + 1. / 3.).to_bits()
                    } else {
                        f64::from(value as f32).to_bits()
                    }
                })
            })
        })
        .collect();

    for &(name, op, precision) in OPERATIONS {
        let mut cpu = cpu();
        let ins = instruction(op, precision);
        let samples = std::array::from_fn::<_, 5, _>(|_| {
            let start = Instant::now();
            for i in 0..ITERATIONS {
                cpu.fpr[1..4].copy_from_slice(&inputs[i % inputs.len()]);
                evaluate(black_box(&mut cpu), black_box(ins)).unwrap();
            }
            start.elapsed().as_secs_f64() * 1e9 / ITERATIONS as f64
        });
        let mut samples = samples;
        samples.sort_unstable_by(f64::total_cmp);
        println!("{name:12} {:9.2} ns/op", samples[2]);
    }
}

#[test]
#[ignore = "run in release for compact helper timings"]
fn benchmark_compact_helpers() {
    const ITERATIONS: usize = 4_000_000;
    let mut random = Random(0x5a72_8d26_4613_c9bf);
    let inputs: [[u64; 2]; 1024] = std::array::from_fn(|i| {
        std::array::from_fn(|_| {
            let value = f64::from(random.next() as i32) / 134_217_728.;
            if i & 3 == 0 {
                (value + 1. / 3.).to_bits()
            } else {
                f64::from(value as f32).to_bits()
            }
        })
    });

    fn measure(name: &str, inputs: &[[u64; 2]; 1024], mut call: impl FnMut(&mut Cpu)) {
        let mut cpu = cpu();
        cpu.fpscr = FX | XX;
        let mut samples = std::array::from_fn::<_, 5, _>(|_| {
            let start = Instant::now();
            for i in 0..ITERATIONS {
                let [a, b] = inputs[i % inputs.len()];
                cpu.fpr[1][0] = a;
                cpu.fpr[2][0] = b;
                call(black_box(&mut cpu));
            }
            start.elapsed().as_secs_f64() * 1e9 / ITERATIONS as f64
        });
        samples.sort_unstable_by(f64::total_cmp);
        println!("{name:16} {:9.2} ns/op", samples[2]);
    }

    measure("mul_f32", &inputs, |cpu| assert!(mul_f32(cpu, 0, 1, 2)));
    measure("sub_f32", &inputs, |cpu| assert!(sub_f32(cpu, 0, 1, 2)));
    measure("add_f32", &inputs, |cpu| assert!(add_f32(cpu, 0, 1, 2)));
    measure("mul_f32_dead", &inputs, |cpu| {
        assert!(mul_f32_dead(cpu, 0, 1, 2));
    });
    measure("fctiwz_unchecked", &inputs, |cpu| {
        fctiwz_unchecked(cpu, 0, 2)
    });
}

#[test]
fn region_dead_flags_restore_state_for_boundary_retry() {
    let mut initial = cpu();
    initial.msr = MSR_FP | 0x0900;
    initial.fpscr = 0x10; // Enable divide-by-zero exceptions.
    initial.fpr[1] = [1f64.to_bits(), 2f64.to_bits()];
    initial.fpr[2] = [0, 0];
    let mut translated = initial.clone();
    assert!(!region::div_f32_dead(&mut translated, 1, 1, 2));
    assert_eq!(translated, initial);
    assert!(!div_f32_dead(&mut translated, 1, 1, 2));
    assert_ne!(translated.fpscr, initial.fpscr);
}

const SEEDS: [u64; 2] = [0xec8a_963a_2974_5d31, 0x493b_9cf4_11e0_8aa7];

struct Comparison {
    current: Cpu,
    reference: Cpu,
}

impl Comparison {
    fn new() -> Self {
        Self {
            current: cpu(),
            reference: cpu(),
        }
    }

    fn check(
        &mut self,
        ins: Instruction,
        operands: [[u64; 2]; 3],
        fpscr: u32,
        control: u32,
        index: usize,
    ) {
        let destination = [0x7ff8_a000_0000_000a, 0x8000_0000_0000_0000];
        for cpu in [&mut self.current, &mut self.reference] {
            cpu.fpr[0] = destination;
            cpu.fpr[1..4].copy_from_slice(&operands);
            cpu.fpscr = fpscr;
            cpu.cr = control.rotate_left(11);
            cpu.msr = if control & 0x1ff != 0 { MSR_FP } else { 0 } | (control & 0x0900);
            cpu.spr[920] = if control & 0x1f != 0 { HID2_PSE } else { 0 };
        }

        let current = if !ins.record
            && self.current.msr & MSR_FP != 0
            && (ins.precision != Pair || self.current.paired_instructions_enabled())
        {
            if let Some(completed) = compact_live_for_test(&mut self.current, ins) {
                if completed {
                    Ok(())
                } else {
                    assert_eq!(
                        self.current.fpr[ins.dst as usize],
                        self.reference.fpr[ins.dst as usize]
                    );
                    assert_eq!(self.current.fpscr, fpscr);
                    assert_eq!(self.current.cr, control.rotate_left(11));
                    let retry = evaluate(&mut self.current, ins);
                    assert!(matches!(
                        retry,
                        Err(Error::Fault(Fault::Program(0x0010_0000)))
                    ));
                    retry
                }
            } else if let Convert(zero) = ins.op
                && (self.current.fpscr & 0x88 == 0 || self.current.msr & 0x0900 == 0)
            {
                if zero {
                    fctiwz_unchecked(&mut self.current, ins.dst, ins.b);
                } else {
                    fctiw_unchecked(&mut self.current, ins.dst, ins.b);
                }
                Ok(())
            } else {
                evaluate(&mut self.current, ins)
            }
        } else {
            evaluate(&mut self.current, ins)
        };
        let reference = execute::<false, true, true>(&mut self.reference, ins);
        let state = |cpu: &Cpu| (cpu.fpr[ins.dst as usize], cpu.fpscr, cpu.cr);
        let actual = state(&self.current);
        let expected = state(&self.reference);
        assert!(
            current == reference && actual == expected,
            "case {index} {ins:?}: operands {operands:016x?}, FPSCR {fpscr:08x}, control {control:08x}\n             current {current:?} {actual:016x?}\nreference {reference:?} {expected:016x?}"
        );
    }
}

#[test]
fn differential_edges() {
    // Both signs run through each slot, including the copied lane of ps_sum.
    let boundaries = [
        0,
        1,
        f64::MIN_POSITIVE.to_bits() - 1,
        f64::MIN_POSITIVE.to_bits(),
        f64::MIN_POSITIVE.to_bits() + 1,
        f64::from(f32::from_bits(1)).to_bits(),
        f64::from(f32::MIN_POSITIVE).to_bits() - 1,
        f64::from(f32::MIN_POSITIVE).to_bits(),
        (1. + f64::from(f32::EPSILON) * 0.5).to_bits() - 1,
        (1. + f64::from(f32::EPSILON) * 0.5).to_bits(),
        (1. + f64::from(f32::EPSILON) * 0.5).to_bits() + 1,
        1_f64.to_bits(),
        1_f64.to_bits() + 1,
        0.5_f64.to_bits(),
        1.5_f64.to_bits(),
        2.5_f64.to_bits(),
        (i32::MAX as f64 + 0.5).to_bits(),
        (i32::MAX as f64 + 1.).to_bits(),
        (i32::MAX as f64 + 1.5).to_bits(),
        f64::from(f32::MAX).to_bits(),
        (f64::from(f32::MAX) + 2_f64.powi(103)).to_bits(),
        f64::MAX.to_bits(),
        f64::INFINITY.to_bits(),
        0x7ff0_0000_0000_0001,
        0x7ff8_4321_8765_4321,
        0x7fff_0000_0000_0017,
    ];
    let sign = 1 << 63;
    let mut comparison = Comparison::new();
    for &(_, op, precision) in OPERATIONS {
        let mut ins = instruction(op, precision);
        for (i, &a) in boundaries.iter().enumerate() {
            for (j, &b) in boundaries.iter().enumerate() {
                let c = boundaries[(i + 5 * j) % boundaries.len()];
                let b = if i & 1 == 0 { b } else { b ^ sign };
                let c = if j & 1 == 0 { c } else { c ^ sign };
                let forward = [[a, a ^ sign], [b, b ^ sign], [c, c ^ sign]];
                let reversed = forward.map(|[low, high]| [high, low]);
                // Isolate each trap enable and exercise every rounding mode.
                for (k, fpscr) in [0, 1, 2, 3, 4, 0x80, 0x40, 0x20, 0x10, 0x08]
                    .into_iter()
                    .enumerate()
                {
                    ins.record = k & 1 == 0;
                    for operands in [forward, reversed] {
                        comparison.check(ins, operands, fpscr, 0x901, i * boundaries.len() + j);
                    }
                }
            }
        }
    }
}

#[test]
fn differential_integer_conversion_endpoints() {
    let mut comparison = Comparison::new();
    for (i, value) in [
        -2147483649.0,
        -2147483648.9,
        -2147483648.0,
        -0.0,
        0.0,
        2147483647.0,
        2147483647.9,
        2147483648.0,
        f64::from_bits(1),
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        f64::from_bits(0x7ff0_0000_0000_0001),
    ]
    .into_iter()
    .enumerate()
    {
        for low in 0..=u8::MAX {
            for summary in [0, FX, XX, FX | XX, FX | XX | VX | FEX, VXSNAN | XX] {
                for zero in [false, true] {
                    let ins = instruction(Convert(zero), Double);
                    let operands = [[0; 2], [value.to_bits(); 2], [0; 2]];
                    let fpscr = u32::from(low) | summary | FI | FR;
                    // Compare both the recording and compact non-recording forms.
                    comparison.check(ins, operands, fpscr, 0x901, i);
                    comparison.check(
                        Instruction {
                            record: false,
                            ..ins
                        },
                        operands,
                        fpscr,
                        1,
                        i,
                    );
                }
            }
        }
    }
}

#[test]
fn differential_widened_single_products() {
    let mut comparison = Comparison::new();
    let mut ins = instruction(Mul, Single);
    ins.record = false;
    for &[a, c] in &[
        [1.5, 1. + f32::EPSILON],      // A midpoint whose upper neighbour is even.
        [1.5, 1. + 3. * f32::EPSILON], // A midpoint whose lower neighbour is even.
        [2.0, 0.75],
        [f32::MAX, 2.0],
        [f32::MIN_POSITIVE, 0.5],
        [f32::from_bits(1), 2.0],
    ] {
        for [a, c] in [[a, c], [-a, c], [a, -c], [-a, -c]] {
            let a = f64::from(a).to_bits();
            let c = f64::from(c).to_bits();
            let operands = [[a; 2], [0; 2], [c; 2]];
            for fpscr in [0, FX | XX, XX | VXCVI | FI | FR, VX | FEX | FX | XX] {
                comparison.check(ins, operands, fpscr, 1, 0);
            }

            // The dead helper may leave the result fields unchanged.
            comparison.current.fpr[1] = operands[0];
            comparison.current.fpr[3] = operands[2];
            comparison.current.fpscr = FX | XX;
            compare_dead_product(&mut comparison.current, &mut comparison.reference, ins);
        }
    }
}

#[test]
fn differential_single_products_with_extreme_f64_operands() {
    let mut comparison = Comparison::new();
    let subnormal = f64::from_bits(0x000f_ffff_ffff_fffd);
    let large = f64::from_bits((2044u64 << 52) | 0xabc0123456789);
    for [a, c] in [
        [subnormal, large],
        [f64::MIN_POSITIVE, large],
        [f64::MIN_POSITIVE, f64::MIN_POSITIVE],
        [large, large],
        [subnormal, 0.0],
        [0.0, large],
        [0.0, f64::INFINITY],
    ] {
        for [a, c] in [[a, c], [-a, c], [a, -c], [-a, -c]] {
            let operands = [[a.to_bits(); 2], [0; 2], [c.to_bits(); 2]];
            for precision in [Single, Pair] {
                let mut ins = instruction(Mul, precision);
                ins.record = false;
                for fpscr in [0, FX | XX, XX | FI | FR] {
                    comparison.check(ins, operands, fpscr, 1, 0);
                }
            }
            let mut ins = instruction(Mul, Single);
            ins.record = false;
            comparison.current.fpr[1] = operands[0];
            comparison.current.fpr[3] = operands[2];
            comparison.current.fpscr = FX | XX;
            compare_dead_product(&mut comparison.current, &mut comparison.reference, ins);
        }
    }
}

fn compare_dead_product(current: &mut Cpu, reference: &mut Cpu, ins: Instruction) {
    reference.fpr = current.fpr;
    reference.fpscr = current.fpscr;
    assert!(mul_f32_dead(current, ins.dst, ins.a, ins.c));
    assert!(execute::<false, true, true>(reference, ins).is_ok());
    let live = !(FI | FR | (31 << 12));
    assert_eq!(current.fpr[0], reference.fpr[0]);
    assert_eq!(current.fpscr & live, reference.fpscr & live);
    assert_eq!(current.cr, reference.cr);
}

#[test]
fn differential_native_boundaries() {
    let sign = 1 << 63;
    let tiny = 2_f64.powi(-80);
    let halfway = 1. + 2_f64.powi(-24);
    let mut comparison = Comparison::new();
    // The f64 approximation is exactly halfway at f32 precision. A tail
    // can be zero, or put the exact result on either side of the midpoint.
    for (op, a, b, c) in [
        (Add, halfway, 0., 0.),
        (Add, halfway, tiny, 0.),
        (Add, halfway, -tiny, 0.),
        (Add, 1., tiny, 0.),
        (Add, 1., -tiny, 0.),
        (Madd, halfway, tiny, 1.),
        (Madd, halfway, -tiny, 1.),
        (Madd, 1. + 2_f64.powi(-27), -1., 1. - 2_f64.powi(-27)),
        (Div, 1., 3., 0.),
        (Mul, 1. + 2_f64.powi(-30), 0., 1. - 2_f64.powi(-30)),
    ] {
        let bits = [a.to_bits(), b.to_bits(), c.to_bits()];
        for precision in [Double, Single, Pair] {
            assert!(native::arithmetic::<false>(op, bits, precision).is_some());
            let lanes = [
                [bits[0], bits[0] ^ sign],
                [bits[1], bits[1] ^ sign],
                [bits[2], bits[2]],
            ];
            comparison.check(instruction(op, precision), lanes, 0, 0x901, 0);
        }
    }
}

#[test]
fn differential_native_add_extreme_normal_exponents() {
    let smallest = 2_f64.powi(-970);
    let largest = f64::from_bits((2046_u64 << 52) - 1);
    let sign = 1 << 63;
    let mut comparison = Comparison::new();
    for (a, b) in [
        (largest, largest),
        (largest, -smallest),
        (-largest, smallest),
        (smallest, -f64::from_bits(smallest.to_bits() + 1)),
    ] {
        for op in [Add, Sub] {
            let bits = [a.to_bits(), b.to_bits(), 0];
            assert!(native::arithmetic::<false>(op, bits, Double).is_some());
            for fpscr in [0, XX | VXSNAN | FR | FI, FX | FEX | VX | 4] {
                comparison.check(
                    instruction(op, Double),
                    [[bits[0], bits[0] ^ sign], [bits[1], bits[1] ^ sign], [0; 2]],
                    fpscr,
                    0x901,
                    0,
                );
            }
        }
    }
    for operand in [smallest.to_bits() - 1, largest.to_bits() + 1, 1] {
        assert!(native::arithmetic::<false>(Add, [operand, operand, 0], Double).is_none());
    }
}

#[test]
fn differential_paired_sums_with_extreme_operands() {
    let mut comparison = Comparison::new();
    let sign = 1 << 63;
    for op in [Add, Sub] {
        let mut ins = instruction(op, Pair);
        ins.record = false;
        for tiny in [
            1,
            f64::MIN_POSITIVE.to_bits(),
            1e-200f64.to_bits(),
            (2f64.powi(-24)).to_bits(),
            (2f64.powi(-25)).to_bits(),
        ] {
            for wide in [
                tiny,
                tiny ^ sign,
                1f64.to_bits(),
                1f64.to_bits() + 3,
                (1.0 + 2f64.powi(-24)).to_bits(),
                (1.0 + 2f64.powi(-24)).to_bits() - 1,
                f64::MAX.to_bits(),
                f64::INFINITY.to_bits(),
                0x7ff0_0000_0000_0001,
            ] {
                let operands = [[wide, wide ^ sign], [tiny ^ sign, tiny], [0; 2]];
                comparison.check(ins, operands, 0, 0x901, 0);
                let mut current = cpu();
                current.fpr[1..4].copy_from_slice(&operands);
                current.fpscr = FX | XX;
                let mut reference = current.clone();
                let completed = if op == Add {
                    region::add_ps_dead(&mut current, 0, 1, 2)
                } else {
                    region::sub_ps_dead(&mut current, 0, 1, 2)
                };
                assert!(completed);
                execute::<false, true, true>(&mut reference, ins).unwrap();
                // Compare sticky causes while ignoring the dead per-result flags.
                let dead = FI | FR | (31 << 12);
                assert_eq!(current.fpr[0], reference.fpr[0], "{op:?} {wide:x} {tiny:x}");
                assert_eq!(current.fpscr & !dead, reference.fpscr & !dead);
            }
        }
    }
}

#[test]
fn dead_paired_sum_exactness_guards() {
    let half_ulp = 2_f64.powi(-24);
    let midpoint = 1.0 + half_ulp;
    let tiny = 2_f64.powi(-80);
    let cases = [
        (1.0, tiny, true),
        (1.0, half_ulp, true),
        (midpoint, tiny, false),
        (midpoint, -tiny, false),
        // Cancellation and all combinations of signed zero inputs.
        (tiny, -tiny, true),
        (0.0, 0.0, true),
        (0.0, -0.0, true),
        (-0.0, 0.0, true),
        (-0.0, -0.0, true),
        // Range boundaries and exceptional operands require the reference path.
        (tiny * tiny, 0.0, false),
        (f64::from(f32::MIN_POSITIVE), 0.0, false),
        (f64::from(f32::MAX), 0.0, false),
        (f64::MAX, f64::MAX, false),
        (f64::INFINITY, 0.0, false),
        (f64::NAN, 0.0, false),
        (f64::from_bits(0x7ff0_0000_0000_0001), 0.0, false),
    ];
    for op in [Add, Sub] {
        let mut ins = instruction(op, Pair);
        ins.record = false;
        for (a, addend, eligible) in cases {
            for lane in 0..2 {
                let mut initial = cpu();
                initial.fpr[0] = [1.0_f64.to_bits(), 2.0_f64.to_bits()];
                initial.fpr[1] = [1.0_f64.to_bits(); 2];
                initial.fpr[2] = [0; 2];
                initial.fpr[1][lane] = a.to_bits();
                initial.fpr[2][lane] = if op == Sub { -addend } else { addend }.to_bits();
                for fpscr in [
                    FX | XX,
                    FX,
                    XX,
                    0,
                    FX | XX | 1,
                    FX | XX | 2,
                    FX | XX | 3,
                    FX | XX | 8,
                ] {
                    initial.fpscr = fpscr;
                    let mut current = initial.clone();
                    let taken = native_arithmetic::<true>(&mut current, op, Pair, [0, 1, 2, 0]);
                    assert_eq!(
                        taken,
                        eligible && fpscr == FX | XX,
                        "{op:?}, {a:?} + {addend:?}, lane {lane}, FPSCR {fpscr:#x}"
                    );
                    if taken {
                        let mut reference = initial.clone();
                        execute::<false, true, true>(&mut reference, ins).unwrap();
                        assert_eq!(current.fpr[0], reference.fpr[0]);
                    } else {
                        assert_eq!(current.fpr, initial.fpr);
                    }
                    assert_eq!(current.fpscr, initial.fpscr);
                }
            }
        }
    }
}

#[test]
fn differential_native_zero_results() {
    let mut comparison = Comparison::new();
    // Exact cancellation, signed zero operands, zero factors and dividends, and fused sums
    // that cancel exactly, in every lane sign combination.
    for (op, a, b, c) in [
        (Add, 1.5_f64, -1.5_f64, 0_f64),
        (Add, 0., -0., 0.),
        (Add, -0., -0., 0.),
        (Sub, 2.25, 2.25, 0.),
        (Sub, -0., 0., 0.),
        (Mul, 0., 0., 3.),
        (Mul, -0., 0., 3.),
        (Mul, 7., 0., -0.),
        (Div, 0., 3., 0.),
        (Div, -0., 3., 0.),
        (Madd, 2., -6., 3.),
        (Madd, 0., -0., 5.),
        (Madd, -0., -0., 5.),
        (Msub, 2., 6., 3.),
        (Nmadd, 2., -6., 3.),
        (Nmsub, 2., 6., 3.),
        (Nmadd, -0., -0., 5.),
        (Round, 0., 0., 0.),
        (Round, 0., -0., 0.),
    ] {
        let bits = [a.to_bits(), b.to_bits(), c.to_bits()];
        for precision in [Double, Single, Pair] {
            assert!(native::arithmetic::<false>(op, bits, precision).is_some());
            for signs in 0..8u64 {
                let flip = |bits: u64, bit: u64| bits ^ ((signs >> bit & 1) << 63);
                let lanes = [
                    [bits[0], flip(bits[0], 0)],
                    [bits[1], flip(bits[1], 1)],
                    [bits[2], flip(bits[2], 2)],
                ];
                comparison.check(instruction(op, precision), lanes, 0, 0x901, signs as usize);
            }
        }
    }
}

fn random_operands(random: &mut Random, distribution: u64) -> [[u64; 2]; 3] {
    let mut operands = std::array::from_fn(|_| {
        std::array::from_fn(|_| {
            let bits = random.next();
            let magnitude = |exponent| (bits & 0x800f_ffff_ffff_ffff) | (exponent << 52);
            match distribution {
                0 => bits,
                1 => f64::from(f32::from_bits(bits as u32)).to_bits(),
                2 => magnitude(573 + (bits >> 52 & 0x7ff) % 901),
                3 => magnitude(894 + (bits >> 52 & 0x7ff) % 260),
                4 => f64::from(f32::from_bits((bits as u32 & 0x807f_ffff) | 0x3f00_0000)).to_bits(),
                _ => magnitude(1007 + (bits >> 52 & 31)),
            }
        })
    });
    if distribution == 6 {
        // Cancellation can make a previously rounded product's tail dominate.
        let [a, b, c] = &mut operands;
        for (b, (&a, &c)) in b.iter_mut().zip(a.iter().zip(c.iter())) {
            let product = f64::from_bits(a) * f64::from_bits(c);
            *b = product.to_bits() ^ (random.next() & (1 << 63 | 7));
        }
    }
    operands
}

fn sweep(cases_per_seed: usize) {
    let mut comparison = Comparison::new();
    for &(name, op, precision) in OPERATIONS {
        for seed in SEEDS {
            let mut random = Random(seed);
            let mut ins = instruction(op, precision);
            for index in 0..cases_per_seed {
                let control = random.next() as u32;
                let mut fpscr = random.next() as u32;
                if control & 0x7000 != 0 {
                    fpscr &= !ENABLES_AND_ROUNDING;
                }
                ins.record = control & 0x200 != 0;
                ins.dst = (control >> 28 & 3) as u8;
                comparison.check(
                    ins,
                    random_operands(&mut random, u64::from(control >> 16 & 7)),
                    fpscr,
                    control,
                    index,
                );
            }
        }
        if cases_per_seed >= 5_000_000 {
            println!("{name:12} {} cases", cases_per_seed * SEEDS.len());
        }
    }
}

#[test]
fn differential_random() {
    sweep(5_000);
}

#[test]
#[ignore = "run in release for ten million cases per instruction"]
fn differential_random_release() {
    sweep(5_000_000);
}

// The previous software evaluation, kept as an oracle for the host arithmetic.
use rustc_apfloat::ieee::{Double as ApDouble, Single as ApSingle};

fn reciprocal_sqrt_reference(bits: u64, precision: Precision) -> u64 {
    let value = f64::from_bits(bits);
    if value == 0. || value.is_infinite() {
        return (1. / value).to_bits();
    }
    let biased = ((bits >> 52) & 0x7ff) as i32;
    let mut significand = bits & 0x000f_ffff_ffff_ffff;
    let mut exponent = biased - 1075;
    if biased == 0 {
        let shift = significand.leading_zeros() - 11;
        significand <<= shift;
        exponent = -1074 - shift as i32;
    } else {
        significand |= 1 << 52;
    }
    if exponent % 2 != 0 {
        significand <<= 1;
        exponent -= 1;
    }
    let root = (u128::from(significand) << 74).isqrt();
    let scale = ApDouble::from_bits(((1023 + 37 - exponent / 2) as u128) << 52);
    let estimate = scale
        .div_r(ApDouble::from_u128(root).value, Rounding::NearestTiesToEven)
        .value;
    if precision == Precision::Double {
        estimate.to_bits() as u64
    } else {
        let single: StatusAnd<ApSingle> = estimate.convert(&mut false);
        let widened: StatusAnd<ApDouble> = single.value.convert(&mut false);
        widened.value.to_bits() as u64
    }
}

#[test]
fn reciprocal_sqrt_matches_software_division() {
    let mut random = Random(SEEDS[0]);
    let mut inputs = vec![
        1,
        2,
        0x000f_ffff_ffff_ffff,
        f64::MIN_POSITIVE.to_bits(),
        f64::MAX.to_bits(),
        1f64.to_bits(),
        4f64.to_bits(),
        f64::from(f32::MIN_POSITIVE).to_bits(),
        f64::from(f32::MAX).to_bits(),
        f64::from(f32::from_bits(1)).to_bits(),
    ];
    for exponent in 0..0x7ff_u64 {
        for _ in 0..64 {
            inputs.push(exponent << 52 | random.next() & 0x000f_ffff_ffff_ffff);
        }
        inputs.push(exponent << 52);
        inputs.push(exponent << 52 | 0x000f_ffff_ffff_ffff);
    }
    for bits in inputs {
        for precision in [Double, Single, Pair] {
            assert_eq!(
                reciprocal_sqrt(bits, precision),
                reciprocal_sqrt_reference(bits, precision),
                "{bits:016x} {precision:?}"
            );
        }
    }
}

/// Inputs whose shifted root lies less than one above a midpoint that ties to the even
/// double below it, the only inputs where `1 / sqrt` can differ from the estimate.
fn reciprocal_sqrt_ties(random: &mut Random, count: usize) -> Vec<u64> {
    let mut ties = Vec::new();
    while ties.len() < count {
        let biased = 1 + random.next() % 2046;
        let odd = (biased as i64 - 1075) % 2 != 0;
        let range = if odd {
            1u64 << 53..1 << 54
        } else {
            1 << 52..1 << 53
        };
        let significand = range.start | (random.next() & (range.start - 1));
        let root = (u128::from(significand) << 74).isqrt() as u64;
        let midpoint = (root >> 11 & !1) << 11 | 1 << 10;
        let square = u128::from(midpoint) * u128::from(midpoint);
        let tied = square.div_ceil(1 << 74) as u64;
        if !range.contains(&tied)
            || odd && tied & 1 != 0
            || (u128::from(tied) << 74).isqrt() as u64 != midpoint
        {
            continue;
        }
        let fraction = if odd { tied >> 1 } else { tied } & 0x000f_ffff_ffff_ffff;
        ties.push(biased << 52 | fraction);
    }
    ties
}

#[test]
fn fast_reciprocal_sqrt_matches_the_integer_root() {
    let mut random = Random(SEEDS[1] ^ 0x9e37_79b9_7f4a_7c15);
    let mut inputs = vec![
        0,
        1 << 63,
        1,
        (1 << 63) | 1,
        0x000f_ffff_ffff_ffff,
        f64::MIN_POSITIVE.to_bits(),
        f64::MIN_POSITIVE.to_bits() | 1 << 63,
        f64::MAX.to_bits(),
        f64::INFINITY.to_bits(),
        f64::NEG_INFINITY.to_bits(),
        0x7ff0_0000_0000_0001,
        0x7ff8_0000_0000_0000,
        0xfff8_4321_8765_4321,
        1f64.to_bits(),
        (-1f64).to_bits(),
        4f64.to_bits(),
        f64::from(f32::MIN_POSITIVE).to_bits(),
        f64::from(f32::MAX).to_bits(),
        f64::from(f32::from_bits(1)).to_bits(),
    ];
    // Both ends of the exponents the odd check accepts.
    for biased in [1u64, 2, 59, 60, 61, 1979, 1980, 1981, 2045, 2046] {
        inputs.extend([0, 1, 0x000f_ffff_ffff_ffff].map(|fraction| biased << 52 | fraction));
        inputs.extend((0..256).map(|_| biased << 52 | random.next() & 0x000f_ffff_ffff_ffff));
    }
    // Any bits: NaNs, infinities, zeros, subnormals and negative values included.
    inputs.extend((0..100_000).map(|_| random.next()));
    // Positive normal values, and squares of doubles and their neighbours.
    for _ in 0..100_000 {
        let bits = (1 + random.next() % 2046) << 52 | random.next() & 0x000f_ffff_ffff_ffff;
        let root = f64::from_bits(bits).sqrt();
        inputs.push(bits);
        let square = (root * root).to_bits();
        inputs.extend([square - 1, square, square + 1]);
    }
    let ties = reciprocal_sqrt_ties(&mut random, 2_000);
    inputs.extend(&ties);

    for &bits in &inputs {
        for precision in [Double, Single, Pair] {
            let Some(fast) = fast_reciprocal_sqrt(bits, precision) else {
                continue;
            };
            assert_eq!(
                fast,
                reciprocal_sqrt_reference(bits, precision),
                "{bits:016x} {precision:?}"
            );
        }
    }
    // The fast path decides nearly every positive normal input in the usual range.
    let left = (0..100_000)
        .filter(|_| {
            let bits = (60 + random.next() % 1921) << 52 | random.next() & 0x000f_ffff_ffff_ffff;
            fast_reciprocal_sqrt(bits, Double).is_none()
        })
        .count();
    assert!(left < 100, "{left} of 100000 left to the integer root");
    // The ties include inputs where `1 / sqrt` is wrong and the integer root is needed.
    let wrong = ties
        .iter()
        .filter(|&&bits| {
            (1. / f64::from_bits(bits).sqrt()).to_bits() != reciprocal_sqrt_reference(bits, Double)
        })
        .count();
    assert!(wrong > 100, "{wrong} of {} ties", ties.len());
    for &bits in &ties {
        if let Some(fast) = fast_reciprocal_sqrt(bits, Double) {
            assert_eq!(fast, reciprocal_sqrt_reference(bits, Double), "{bits:016x}");
        }
    }
}

#[test]
#[ignore = "run in release for twenty million inputs and twenty thousand ties"]
fn fast_reciprocal_sqrt_release() {
    let mut random = Random(SEEDS[0] ^ 0x6a09_e667_f3bc_c908);
    let mut inputs = reciprocal_sqrt_ties(&mut random, 20_000);
    inputs.extend((0..20_000_000).map(|_| (1 + random.next() % 2046) << 52 | random.next() >> 12));
    let mut left = 0;
    for bits in inputs {
        let reference = reciprocal_sqrt_reference(bits, Double);
        match fast_reciprocal_sqrt(bits, Double) {
            Some(fast) => assert_eq!(fast, reference, "{bits:016x}"),
            None => left += 1,
        }
        if let Some(root) = (60..=1980)
            .contains(&(bits >> 52))
            .then(|| f64::from_bits(bits).sqrt())
        {
            let value = f64::from_bits(bits);
            assert_eq!(
                split_root_excess(value, root).to_bits(),
                root.mul_add(root, -value).to_bits()
            );
        }
    }
    println!("{left} inputs left to the integer root");
}

#[test]
fn split_root_excess_matches_the_fused_one() {
    let mut random = Random(SEEDS[0] ^ 0x2545_f491_4f6c_dd1d);
    let mut inputs: Vec<u64> = reciprocal_sqrt_ties(&mut random, 500);
    inputs.extend((0..200_000).map(|_| (60 + random.next() % 1921) << 52 | random.next() >> 12));
    for bits in inputs {
        if !(60..=1980).contains(&(bits >> 52)) {
            continue;
        }
        let value = f64::from_bits(bits);
        let root = value.sqrt();
        assert_eq!(
            split_root_excess(value, root).to_bits(),
            root.mul_add(root, -value).to_bits(),
            "{bits:016x}"
        );
    }
}

#[test]
fn native_reciprocal_sqrt_matches_the_reference() {
    let mut random = Random(SEEDS[0] ^ SEEDS[1] ^ 0x1234);
    let mut inputs: Vec<u64> = (0..100_000).map(|_| random.next()).collect();
    inputs.extend((0..100_000).map(|_| (1 + random.next() % 2046) << 52 | random.next() >> 12));
    inputs.extend(reciprocal_sqrt_ties(&mut random, 500));
    // Estimates at both ends of the single range: the input exponent is about -2 times theirs.
    for biased in (1023 - 260..=1023 - 248).chain(1023 + 246..=1023 + 258) {
        inputs.extend((0..64).map(|_| biased << 52 | random.next() >> 12));
    }
    for bits in inputs {
        for precision in [Double, Pair] {
            let operands = [0, bits, 0];
            let live = native::arithmetic::<false>(ReciprocalSqrt, operands, precision);
            let dead = native::arithmetic::<true>(ReciprocalSqrt, operands, precision);
            assert_eq!(live, dead, "{bits:016x} {precision:?}");
            let Some((value, causes, fraction)) = live else {
                continue;
            };
            assert_eq!(
                (value, causes, fraction),
                (reciprocal_sqrt_reference(bits, precision), 0, 0),
                "{bits:016x} {precision:?}"
            );
            let slow = arithmetic(
                ReciprocalSqrt,
                operands,
                precision,
                Rounding::NearestTiesToEven,
                0,
            );
            assert_eq!(slow, (value, 0, 0), "{bits:016x} {precision:?}");
            let mut cpu = cpu();
            classify_result(&mut cpu, value, precision);
            assert_eq!(
                cpu.fpscr >> 12 & 31,
                native::result_class(value),
                "{bits:016x}"
            );
        }
    }
}

#[test]
fn widening_square_halves_matches_the_128_bit_product() {
    let mut random = Random(SEEDS[0] ^ SEEDS[1]);
    let mut values = vec![
        0,
        1,
        u64::from(u32::MAX),
        1 << 32,
        u64::MAX,
        u64::MAX - 1,
        1 << 63,
    ];
    values.extend((0..100_000).map(|_| random.next()));
    for value in values {
        assert_eq!(
            widening_square_halves(value),
            u128::from(value) * u128::from(value),
            "{value:#x}"
        );
    }
}

#[test]
fn shifted_root_matches_the_integer_square_root() {
    let mut random = Random(SEEDS[1]);
    let check = |significand: u64| {
        assert_eq!(
            shifted_root(significand),
            u64::try_from((u128::from(significand) << 74).isqrt()).unwrap(),
            "{significand:#x}"
        );
    };
    for significand in [
        1 << 52,
        (1 << 52) + 1,
        (1 << 53) - 1,
        1 << 53,
        (1 << 54) - 2,
    ] {
        check(significand);
    }
    for _ in 0..200_000 {
        let significand = (1 << 52) | (random.next() & ((1 << 53) - 1));
        check(significand);
        // Squares and their neighbours, where the root changes.
        let root = (1 << 26) | (random.next() & ((1 << 26) - 1));
        let square = root * root;
        for significand in [square - 1, square, square + 1] {
            if (1 << 52..1 << 54).contains(&significand) {
                check(significand);
            }
        }
    }
}
