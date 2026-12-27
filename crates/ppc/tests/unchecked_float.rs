use alchemii_ppc::{Cpu, Float, FloatOp, HID2_PSE, MSR_FP, Precision, float};
use std::{hint::black_box, time::Instant};

#[inline(always)]
fn compare_timings(
    cpu: &mut Cpu,
    iterations: usize,
    mut legacy: impl FnMut(&mut Cpu, usize),
    mut compact: impl FnMut(&mut Cpu, usize),
) -> (f64, f64) {
    #[inline(always)]
    fn measure(cpu: &mut Cpu, iterations: usize, mut execute: impl FnMut(&mut Cpu, usize)) -> f64 {
        let start = Instant::now();
        for i in 0..iterations {
            execute(cpu, i);
        }
        start.elapsed().as_secs_f64() * 1e9 / iterations as f64
    }

    let mut baseline = [0.; 7];
    let mut specialized = [0.; 7];
    for (sample, (old, new)) in baseline.iter_mut().zip(&mut specialized).enumerate() {
        if sample % 2 == 0 {
            *old = measure(cpu, iterations, &mut legacy);
            *new = measure(cpu, iterations, &mut compact);
        } else {
            *new = measure(cpu, iterations, &mut compact);
            *old = measure(cpu, iterations, &mut legacy);
        }
    }
    baseline.sort_unstable_by(f64::total_cmp);
    specialized.sort_unstable_by(f64::total_cmp);
    (baseline[3], specialized[3])
}

#[test]
#[ignore = "run in release for unchecked instruction timings"]
fn benchmark_unchecked_arithmetic() {
    const ITERATIONS: usize = 1_000_000;
    let inputs: Vec<_> = (0..1024)
        .map(|i| {
            std::array::from_fn::<_, 3, _>(|j| {
                let x = f64::from((i * 37 + j as i32 * 541) % 1024 - 512) / 73.;
                [x.to_bits(), f64::from(x as f32).to_bits()]
            })
        })
        .collect();

    macro_rules! bench {
        ($helper:ident, $op:expr, $precision:ident; $compact:ident($($arg:expr),+)) => {{
            let mut cpu = Cpu {
                msr: MSR_FP,
                ..Cpu::default()
            };
            cpu.spr[920] = HID2_PSE;
            let legacy = |cpu: &mut Cpu, i: usize| {
                cpu.fpr[1..4].copy_from_slice(&inputs[i % inputs.len()]);
                assert!(float::$helper(
                    black_box(cpu),
                    Float {
                        op: $op,
                        precision: Precision::$precision,
                        dst: 0,
                        a: 1,
                        b: 2,
                        c: 3,
                        record: false,
                    },
                ));
            };
            let compact = |cpu: &mut Cpu, i: usize| {
                cpu.fpr[1..4].copy_from_slice(&inputs[i % inputs.len()]);
                assert!(float::$compact(black_box(cpu), 0, $($arg),+));
            };
            let (baseline, specialized) = compare_timings(&mut cpu, ITERATIONS, legacy, compact);
            println!("{}: {baseline:.2} -> {specialized:.2} ns/op", stringify!($compact));
        }};
    }
    bench!(add_unchecked, FloatOp::Add, Double; add_f64(1, 2));
    bench!(sub_unchecked, FloatOp::Sub, Double; sub_f64(1, 2));
    bench!(mul_unchecked, FloatOp::Mul, Double; mul_f64(1, 3));
    bench!(madd_unchecked, FloatOp::Madd, Double; madd_f64(1, 2, 3));
    bench!(round_single_unchecked, FloatOp::Round, Single; round_single_f32(2));
    bench!(add_unchecked, FloatOp::Add, Pair; add_ps(1, 2));
    bench!(mul_unchecked, FloatOp::Mul, Pair; mul_ps(1, 3));
    bench!(madd_scalar0_unchecked, FloatOp::MaddScalar(0), Pair; madd_scalar0_ps(1, 2, 3));
}

#[test]
fn unchecked_compare_and_convert_keep_status_and_lane_bits() {
    let distinct = 0x8000_0000_0000_0000;
    let mut cpu = Cpu {
        msr: MSR_FP,
        ..Cpu::default()
    };
    cpu.fpr[1] = [f64::INFINITY.to_bits(), (-0.0f64).to_bits()];
    cpu.fpr[2] = [0x7ff0_0000_0000_0001, 0];
    cpu.fpscr = 0x0010_0000;
    float::compare_unchecked(&mut cpu, 6, 1, 2, 1, true, false);
    assert_eq!(cpu.cr, 0x20);
    assert_eq!(cpu.fpscr, 0x2010_2000);
    float::compare_unchecked(&mut cpu, 6, 1, 2, 0, true, true);
    assert_eq!(cpu.cr, 0x0a00_0010);
    assert_eq!(cpu.fpscr, 0xa118_1000);

    cpu.fpr[3] = [5.5f64.to_bits(), distinct];
    cpu.fpscr = 0;
    float::convert_unchecked(&mut cpu, 3, 3, false, true);
    assert_eq!(cpu.fpr[3], [0xfff8_0000_0000_0006, distinct]);
    assert_eq!(cpu.fpscr, 0x8206_0000);
    assert_eq!(cpu.cr, 0x0800_0010);

    cpu.fpr[3][0] = f64::INFINITY.to_bits();
    cpu.fpscr = 0x80;
    float::convert_unchecked(&mut cpu, 3, 3, true, false);
    assert_eq!(cpu.fpr[3], [f64::INFINITY.to_bits(), distinct]);
    assert_eq!(cpu.fpscr, 0xe000_0180);
}

#[test]
fn unchecked_conversion_matches_reference_at_integer_boundaries() {
    let inputs = [
        0,
        (-0.0f64).to_bits(),
        1,
        (1 << 63) | 1,
        0.5f64.to_bits(),
        (-1.5f64).to_bits(),
        (f64::from(i32::MAX) + 0.5).to_bits(),
        (f64::from(i32::MIN) - 0.5).to_bits(),
        f64::from(i32::MIN).to_bits(),
        f64::from(i32::MAX).to_bits(),
        f64::INFINITY.to_bits(),
        f64::NEG_INFINITY.to_bits(),
        f64::NAN.to_bits(),
        f64::INFINITY.to_bits() | 1,
    ];
    for bits in inputs {
        for sticky in [0, 0x8200_0000, 0x7e02_3000] {
            for enables in [0, 0x08, 0x80, 0xf8] {
                for rn in 0..4 {
                    for zero in [false, true] {
                        for record in [false, true] {
                            let mut actual = Cpu {
                                msr: MSR_FP,
                                fpscr: sticky | enables | rn,
                                cr: 0x1357_9bdf,
                                ..Cpu::default()
                            };
                            actual.fpr[1] = [bits, u64::MAX];
                            let mut reference = actual.clone();
                            float::convert_unchecked(&mut actual, 1, 1, zero, record);
                            assert!(
                                float::evaluate(
                                    &mut reference,
                                    Float {
                                        op: FloatOp::Convert(zero),
                                        precision: Precision::Double,
                                        dst: 1,
                                        a: 0,
                                        b: 1,
                                        c: 0,
                                        record,
                                    },
                                )
                                .is_ok()
                            );
                            assert_eq!(
                                actual, reference,
                                "{bits:#x} {sticky:#x} {enables:#x} {rn} {zero} {record}"
                            );
                        }
                    }
                }
            }
        }
    }
}

fn dead_arithmetic(cpu: &mut Cpu, ins: Float) -> Option<bool> {
    use FloatOp::*;
    let Float {
        dst,
        a,
        b,
        c,
        precision,
        ..
    } = ins;
    macro_rules! across_precisions {
        ($double:ident, $single:ident, $pair:ident; $($arg:ident),+) => {
            match precision {
                Precision::Double => float::$double(cpu, dst, $($arg),+),
                Precision::Single => float::$single(cpu, dst, $($arg),+),
                Precision::Pair => float::$pair(cpu, dst, $($arg),+),
            }
        };
    }
    Some(match ins.op {
        Add => across_precisions!(add_f64_dead, add_f32_dead, add_ps_dead; a, b),
        Sub => across_precisions!(sub_f64_dead, sub_f32_dead, sub_ps_dead; a, b),
        Mul => across_precisions!(mul_f64_dead, mul_f32_dead, mul_ps_dead; a, c),
        Div => across_precisions!(div_f64_dead, div_f32_dead, div_ps_dead; a, b),
        Madd => across_precisions!(madd_f64_dead, madd_f32_dead, madd_ps_dead; a, b, c),
        Msub => across_precisions!(msub_f64_dead, msub_f32_dead, msub_ps_dead; a, b, c),
        Nmadd => across_precisions!(nmadd_f64_dead, nmadd_f32_dead, nmadd_ps_dead; a, b, c),
        Nmsub => across_precisions!(nmsub_f64_dead, nmsub_f32_dead, nmsub_ps_dead; a, b, c),
        Round => float::round_single_f32_dead(cpu, dst, b),
        Sum(0) => float::sum0_ps_dead(cpu, dst, a, b, c),
        Sum(1) => float::sum1_ps_dead(cpu, dst, a, b, c),
        MulScalar(0) => float::mul_scalar0_ps_dead(cpu, dst, a, c),
        MulScalar(1) => float::mul_scalar1_ps_dead(cpu, dst, a, c),
        MaddScalar(0) => float::madd_scalar0_ps_dead(cpu, dst, a, b, c),
        MaddScalar(1) => float::madd_scalar1_ps_dead(cpu, dst, a, b, c),
        ReciprocalSqrt => match precision {
            Precision::Double => float::rsqrte_f64_dead(cpu, dst, b),
            Precision::Pair => float::rsqrte_ps_dead(cpu, dst, b),
            Precision::Single => return None,
        },
        _ => return None,
    })
}

#[test]
fn dead_flags_match_reference_sequences() {
    use FloatOp::*;
    use Precision::*;

    const SEQUENCES: usize = 16_384;
    const FX_XX: u32 = 0x8200_0000;
    const ARITHMETIC: [FloatOp; 16] = [
        Add,
        Sub,
        Mul,
        Div,
        Madd,
        Msub,
        Nmadd,
        Nmsub,
        Round,
        Sum(0),
        Sum(1),
        MulScalar(0),
        MulScalar(1),
        MaddScalar(0),
        MaddScalar(1),
        ReciprocalSqrt,
    ];
    const BIT_OPS: [FloatOp; 6] = [Move, Abs, Neg, Nabs, Select, Merge(1, 0)];
    let midpoint = (1.0 + f64::from(f32::EPSILON) / 2.0).to_bits();
    let edge = [
        0,
        1,
        f64::MIN_POSITIVE.to_bits() - 1,
        f64::MIN_POSITIVE.to_bits(),
        f64::MAX.to_bits(),
        f64::INFINITY.to_bits(),
        f64::NAN.to_bits(),
        f64::INFINITY.to_bits() + 1,
        midpoint - 1,
        midpoint,
        midpoint + 1,
        f64::from(f32::MIN_POSITIVE).to_bits() - 1,
        f64::from(f32::MIN_POSITIVE).to_bits(),
        f64::from(f32::MAX).to_bits(),
        f64::from(f32::MAX).to_bits() + 1,
        2f64.powi(128).to_bits(),
        2f64.powi(-149).to_bits(),
        2f64.powi(-150).to_bits(),
    ];
    let mut seed = 0xc6f5_de91_82ae_9a41u64;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut instructions = 0;
    let mut dead_calls = 0;
    let mut faults = 0;
    for case in 0..SEQUENCES {
        let pse = case % 16 != 0;
        let mut reference = Cpu {
            msr: MSR_FP | if case & 1 != 0 { 0x0900 } else { 0 },
            fpscr: match case % 16 {
                0..=3 => FX_XX,
                4 => 0,
                5 => FX_XX & (1 << 31),
                6 => FX_XX & (1 << 25),
                7..=9 => FX_XX | ((case % 16) as u32 - 6),
                10..=14 => FX_XX | (8 << (case % 16 - 10)),
                _ => FX_XX | (random() as u32 & !0xfb),
            },
            cr: random() as u32,
            ..Cpu::default()
        };
        reference.spr[920] = if pse { HID2_PSE } else { 0 };
        for reg in &mut reference.fpr[..8] {
            for lane in reg {
                let bits = random();
                *lane = match case / 16 % 4 {
                    0 => bits,
                    1 if bits & 3 != 0 => {
                        edge[(bits >> 3) as usize % edge.len()] | (bits & (1 << 63))
                    }
                    _ => (f64::from((bits >> 32) as i32) / 73.).to_bits(),
                };
            }
        }
        let mut actual = reference.clone();
        let length = 2 + random() as usize % 11;
        let sequence: Vec<_> = (0..length)
            .map(|_| {
                let selector = random() as usize % (ARITHMETIC.len() + BIT_OPS.len());
                let op = if selector < ARITHMETIC.len() {
                    ARITHMETIC[selector]
                } else {
                    BIT_OPS[selector - ARITHMETIC.len()]
                };
                let precision = match op {
                    Sum(_) | MulScalar(_) | MaddScalar(_) | Merge(..) => Pair,
                    Round => Single,
                    ReciprocalSqrt => [Double, Pair][random() as usize % 2],
                    _ => [Single, Double, Pair][random() as usize % 3],
                };
                Float {
                    op,
                    precision,
                    dst: (random() % 8) as u8,
                    a: (random() % 8) as u8,
                    b: (random() % 8) as u8,
                    c: (random() % 8) as u8,
                    record: random().is_multiple_of(8),
                }
            })
            .collect();
        for (index, &ins) in sequence.iter().enumerate() {
            let can_defer = !ins.record
                && sequence[index + 1..]
                    .iter()
                    .take_while(|later| !later.record && (pse || later.precision != Pair))
                    .any(|later| ARITHMETIC.contains(&later.op));
            let expected = float::evaluate(&mut reference, ins).is_ok();
            let fast = if can_defer && (pse || ins.precision != Pair) {
                dead_arithmetic(&mut actual, ins)
            } else {
                None
            };
            let completed = if let Some(completed) = fast {
                dead_calls += 1;
                completed
            } else {
                float::evaluate(&mut actual, ins).is_ok()
            };
            let context = || format!("sequence {case}, instruction {index}: {ins:?}");
            instructions += 1;
            assert_eq!(completed, expected, "{}", context());
            assert_eq!(actual.fpr, reference.fpr, "{}", context());
            assert_eq!(actual.cr, reference.cr, "{}", context());
            if !completed || ins.record || ARITHMETIC.contains(&ins.op) && fast.is_none() {
                assert_eq!(actual.fpscr, reference.fpscr, "{}", context());
            }
            if !completed {
                faults += 1;
                break;
            }
        }
        assert_eq!(actual.fpscr, reference.fpscr, "sequence {case}");
    }
    assert!(dead_calls > 20_000);
    assert!(faults > 0);
    println!(
        "{SEQUENCES} sequences, {instructions} instructions, {dead_calls} dead-helper calls, {faults} faults"
    );
}

#[test]
fn dead_flags_commit_only_after_both_paired_lanes_pass() {
    use FloatOp::*;
    use Precision::*;

    const FX_XX: u32 = 0x8200_0000;
    let mut initial = Cpu {
        msr: MSR_FP,
        fpscr: FX_XX | 0x1000,
        ..Cpu::default()
    };
    initial.spr[920] = HID2_PSE;
    let mul = Float {
        op: Mul,
        precision: Pair,
        dst: 1,
        a: 1,
        b: 0,
        c: 2,
        record: false,
    };
    let round = Float {
        op: Round,
        precision: Single,
        dst: 3,
        b: 1,
        ..mul
    };
    initial.fpr[1][0] = 2f64.to_bits();
    initial.fpr[2] = [3f64.to_bits(), 1f64.to_bits()];
    for lane in [
        1f64.to_bits(),
        0x7ff0_0000_0000_0001,
        (1.0 + f64::from(f32::EPSILON) / 2.0).to_bits(),
    ] {
        let mut actual = initial.clone();
        actual.fpr[1][1] = lane;
        let mut reference = actual.clone();
        assert_eq!(dead_arithmetic(&mut actual, mul), Some(true));
        assert!(float::evaluate(&mut reference, mul).is_ok());
        assert_eq!(actual.fpr, reference.fpr);
        if lane == 1f64.to_bits() {
            assert_eq!(actual.fpscr, initial.fpscr);
            assert_ne!(actual.fpscr, reference.fpscr);
        } else {
            assert_eq!(actual.fpscr, reference.fpscr);
        }
        assert!(float::evaluate(&mut actual, round).is_ok());
        assert!(float::evaluate(&mut reference, round).is_ok());
        assert_eq!(actual, reference);
    }
}

#[test]
#[ignore = "run in release for six-instruction sequence timings"]
fn benchmark_unchecked_sequence() {
    const ITERATIONS: usize = 1_000_000;
    let mut cpu = Cpu {
        msr: MSR_FP,
        fpscr: 0x8200_0000,
        ..Cpu::default()
    };
    cpu.fpr[1][0] = 0.713_f64.to_bits();
    cpu.fpr[2][0] = 0.331_f64.to_bits();
    cpu.fpr[3][0] = 0.927_f64.to_bits();
    let legacy = |cpu: &mut Cpu, _| {
        let cpu = black_box(cpu);
        let double = Precision::Double;
        assert!(float::mul_unchecked_dead_flags(cpu, 4, 1, 0, 2, double));
        assert!(float::madd_unchecked_dead_flags(cpu, 5, 2, 4, 3, double));
        assert!(float::sub_unchecked_dead_flags(cpu, 6, 5, 1, 0, double));
        assert!(float::mul_unchecked_dead_flags(cpu, 7, 6, 0, 2, double));
        assert!(float::madd_unchecked_dead_flags(cpu, 8, 7, 5, 2, double));
        assert!(float::add_unchecked(
            cpu,
            Float {
                op: FloatOp::Add,
                precision: double,
                dst: 0,
                a: 8,
                b: 3,
                c: 0,
                record: false,
            },
        ));
    };
    let compact = |cpu: &mut Cpu, _| {
        let cpu = black_box(cpu);
        assert!(float::mul_f64_dead(cpu, 4, 1, 2));
        assert!(float::madd_f64_dead(cpu, 5, 2, 4, 3));
        assert!(float::sub_f64_dead(cpu, 6, 5, 1));
        assert!(float::mul_f64_dead(cpu, 7, 6, 2));
        assert!(float::madd_f64_dead(cpu, 8, 7, 5, 2));
        assert!(float::add_f64(cpu, 0, 8, 3));
    };
    let (baseline, specialized) = compare_timings(&mut cpu, ITERATIONS, legacy, compact);
    println!("six FP instructions: {baseline:.2} -> {specialized:.2} ns/sequence");
}
