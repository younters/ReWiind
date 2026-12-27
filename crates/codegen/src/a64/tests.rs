//! Small cases with known answers. The random programs in `crate::tests` cover what the code
//! means; these say what it should look like, and check the encoder over whole ranges.

use super::emit::{RelocKind, integer};
use super::inst::{Given, Keep};
use super::isel::logical;
use super::{Abi, Code, Returns, Target, compile, thunk};
use crate::{module, opt, parse, place, switch};

/// What a logical immediate stands for, from its three fields.
fn decode(n: u32, immr: u32, imms: u32) -> Option<u64> {
    let size = 1 << (31 - (n << 6 | !imms & 0x3f).leading_zeros());
    let ones = imms & (size - 1);
    if size < 2 || ones == size - 1 || immr >= size {
        return None;
    }
    let mask = u64::MAX >> (64 - size);
    let element = (1u64 << (ones + 1)) - 1;
    let turned = match immr {
        0 => element,
        r => (element >> r | element << (size - r)) & mask,
    };
    Some((0..64 / size).fold(0, |all, k| all | turned << (k * size)))
}

#[test]
fn logical_immediates() {
    let mut count = 0;
    for fields in 0..1u32 << 13 {
        let (n, immr, imms) = (fields >> 12, fields >> 6 & 63, fields & 63);
        let Some(value) = (n << 6 | !imms & 0x3f != 0)
            .then(|| decode(n, immr, imms))
            .flatten()
        else {
            continue;
        };
        count += 1;
        assert_eq!(logical(value, true), Some(fields << 10), "{value:x}");
        if n == 0 {
            let low = value & 0xffff_ffff;
            assert_eq!(logical(low, false), Some(fields << 10), "{low:x}");
        }
    }
    // As many as there are.
    assert_eq!(count, 5334);
    for value in [0, u64::MAX, 5, 0x1234_5678, 0xffff_0000_0000_fffe] {
        assert_eq!(logical(value, true), None, "{value:x}");
    }
    assert_eq!(logical(0xffff_ffff, false), None);
}

/// What the instructions that make a constant leave in the register.
fn made(words: &[u32]) -> u64 {
    let mut value = 0u64;
    for &word in words {
        assert_eq!(word & 31, 3);
        let wide = word >> 31 != 0;
        let shift = (word >> 21 & 3) * 16;
        let half = u64::from(word >> 5 & 0xffff) << shift;
        match word >> 23 & 0xff {
            0b1010_0101 => value = half,
            0b0010_0101 => value = !half,
            0b1110_0101 => value = value & !(0xffff << shift) | half,
            0b0110_0100 => {
                let n = word >> 22 & 1;
                value = decode(n, word >> 16 & 63, word >> 10 & 63).expect("an immediate");
            }
            _ => panic!("{word:08x}"),
        }
        if !wide {
            value &= 0xffff_ffff;
        }
    }
    value
}

#[test]
fn integer_constants() {
    let halves = [0u64, 1, 0x8000, 0xffff, 0x5555, 0x1234];
    for n in 0..6 * 6 * 6 * 6 {
        let value = (0..4).fold(0, |v, k| v << 16 | halves[n / 6usize.pow(k) % 6]);
        let mut words = Vec::new();
        integer(&mut words, 3, value);
        assert_eq!(made(&words), value, "{value:x}");
        assert!(words.len() <= 4);
    }
    for (value, words) in [
        (0, 1),
        (0xffff_ffff, 1),
        (u64::MAX, 1),
        (0xff00_ff00, 1),
        (0x12345, 2),
    ] {
        let mut made = Vec::new();
        integer(&mut made, 3, value);
        assert_eq!(made.len(), words, "{value:x}");
    }
}

const DECLARED: &str = r#"
declare i32 @out(ptr, i32)
declare void @seldom(ptr, i32) #1
declare i32 @llvm.bswap.i32(i32)
declare double @llvm.fma.f64(double, double, double)
declare double @llvm.arithmetic.fence.f64(double)
attributes #1 = { cold nounwind }
!5 = !{!"branch_weights", i32 1, i32 4095}
"#;

fn code(function: &str) -> Code {
    let text = format!("{function}{DECLARED}");
    let parsed = parse::module(&text).expect("the text");
    let mut f = module::prepared(&parsed, 0).expect("the function");
    opt::optimize(&mut f);
    switch::lower(&mut f);
    let freq = place::place(&mut f);
    compile(&f, &freq, Abi::C, &|_| Abi::C, Keep::ALL).expect("the code")
}

#[track_caller]
fn expect(function: &str, words: &[u32]) {
    let code = code(function);
    let got: Vec<u32> = code
        .bytes
        .chunks(4)
        .map(|b| u32::from_le_bytes(b.try_into().expect("a word")))
        .collect();
    assert!(got == words, "got {got:08x?}");
}

/// Two values trade places around a loop: three moves, nothing on the stack.
#[test]
fn exchanged_in_a_loop() {
    expect(
        r#"
define i32 @sum(ptr %m, i32 %n) {
start:
  br label %loop
loop:
  %i = phi i32 [ 0, %start ], [ %next, %loop ]
  %a = phi i32 [ 1, %start ], [ %b, %loop ]
  %b = phi i32 [ 2, %start ], [ %a, %loop ]
  %s = phi i32 [ 0, %start ], [ %t, %loop ]
  %x = xor i32 %s, %a
  %t = add i32 %x, %i
  %next = add i32 %i, 1
  %c = icmp ult i32 %next, %n
  br i1 %c, label %loop, label %end
end:
  ret i32 %t
}
"#,
        &[
            0x5280_004c, // mov w12, #0x2
            0x5280_000d, // mov w13, #0x0
            0x5280_002e, // mov w14, #0x1
            0x5280_000f, // mov w15, #0x0
            0x1100_05eb, // add w11, w15, #0x1
            0x4a0d_01ca, // eor w10, w14, w13
            0x0b0f_014d, // add w13, w10, w15
            0x6b01_017f, // cmp w11, w1
            0x5400_00c2, // b.hs +0x18
            0xaa0b_03ef, // mov x15, x11
            0xaa0e_03f1, // mov x17, x14
            0xaa0c_03ee, // mov x14, x12
            0xaa11_03ec, // mov x12, x17
            0x17ff_fff7, // b -0x24
            0xaa0d_03e0, // mov x0, x13
            0xd65f_03c0, // ret
        ],
    );
}

/// A value that lives across a call goes to a register the callee keeps.
#[test]
fn kept_across_a_call() {
    expect(
        r#"
define i32 @across(ptr %m, i32 %a, i32 %b) {
start:
  %x = call i32 @out(ptr %m, i32 %b)
  %y = add i32 %x, %a
  ret i32 %y
}
"#,
        &[
            0xa9be_7bfd, // stp x29, x30, [sp, #-0x20]!
            0x9100_03fd, // mov x29, sp
            0xa901_47f3, // stp x19, x17, [sp, #0x10]
            0xaa01_03f3, // mov x19, x1
            0xaa02_03e1, // mov x1, x2
            0x9400_0000, // bl +0x14
            0x0b13_0000, // add w0, w0, w19
            0xa941_47f3, // ldp x19, x17, [sp, #0x10]
            0xa8c2_7bfd, // ldp x29, x30, [sp], #0x20
            0xd65f_03c0, // ret
        ],
    );
}

/// The likely way saves no register for a rare call.
#[test]
fn rare_calls_cost_the_likely_way_nothing() {
    expect(
        r#"
define i32 @rare(ptr %m, i32 %a) {
start:
  %c = icmp eq i32 %a, 7
  br i1 %c, label %slow, label %on, !prof !5
slow:
  call void @seldom(ptr %m, i32 %a)
  br label %on
on:
  %y = add i32 %a, 1
  ret i32 %y
}
"#,
        &[
            0x7100_1c3f, // cmp w1, #0x7
            0x5400_0060, // b.eq +0xc
            0x1100_0420, // add w0, w1, #0x1
            0xd65f_03c0, // ret
            0xf81f_0ffe, // str x30, [sp, #-0x10]!
            0x9400_0000, // bl the thunk, which keeps w1
            0xf841_07fe, // ldr x30, [sp], #0x10
            0x17ff_fffb, // b -0x14
        ],
    );
}

/// A pair of loads, a bit field, a byte swap and a multiply that adds.
#[test]
fn fields() {
    expect(
        r#"
define i32 @fields(ptr %m, i64 %w, i32 %k) {
start:
  %p0 = getelementptr inbounds i8, ptr %m, i64 8
  %a = load i32, ptr %p0
  %p1 = getelementptr inbounds i8, ptr %m, i64 12
  %b = load i32, ptr %p1
  %r = lshr i32 %a, 5
  %f = and i32 %r, 255
  %q = call i32 @llvm.bswap.i32(i32 %b)
  %g = zext i32 %q to i64
  %p = getelementptr inbounds i8, ptr %m, i64 %g
  %h = load i8, ptr %p
  %e = zext i8 %h to i32
  %t = mul i32 %e, %k
  %u = add i32 %t, %f
  ret i32 %u
}
"#,
        &[
            0x2941_380f, // ldp w15, w14, [x0, #0x8]
            0x5ac0_09ce, // rev w14, w14
            0x386e_680e, // ldrb w14, [x0, x14]
            0x5305_31ef, // ubfx w15, w15, #5, #8
            0x1b0e_3c40, // madd w0, w2, w14, w15
            0xd65f_03c0, // ret
        ],
    );
}

/// Multiply and add in one, and a constant without a literal.
#[test]
fn floats() {
    expect(
        r#"
define void @float(ptr %m, double %x, double %y) {
start:
  %p0 = getelementptr inbounds i8, ptr %m, i64 16
  %a = load double, ptr %p0
  %z = call double @llvm.fma.f64(double %x, double %y, double %a)
  %h = fmul double %z, 0x3FE0000000000000
  %p1 = getelementptr inbounds i8, ptr %m, i64 24
  store double %h, ptr %p1
  ret void
}
"#,
        &[
            0xfd40_081e, // ldr d30, [x0, #0x10]
            0x1f41_781e, // fmadd d30, d0, d1, d30
            0x1e6c_101d, // fmov d29, #0.50000000
            0x1e7d_0bde, // fmul d30, d30, d29
            0xfd00_0c1e, // str d30, [x0, #0x18]
            0xd65f_03c0, // ret
        ],
    );
}

/// The result is negated, never the operands: their exact cancellation has to give -0.
#[test]
fn a_negated_fused_result() {
    expect(
        r#"
define double @negated(double %x, double %y, double %a) {
start:
  %n = fneg double %a
  %z = call double @llvm.fma.f64(double %x, double %y, double %n)
  %f = call double @llvm.arithmetic.fence.f64(double %z)
  %r = fneg double %f
  ret double %r
}
"#,
        &[
            0x1f61_881e, // fnmsub d30, d0, d1, d2
            0x1e61_43c0, // fneg d0, d30
            0xd65f_03c0, // ret
        ],
    );
}

/// A cold call's thunk saves what its caller has in use, whole vectors included.
#[test]
fn thunks() {
    let keep = |ints, floats| Keep { ints, floats };
    let length = |returns, keep| thunk(0, returns, keep, Given::default()).bytes.len() / 4;
    let none = keep(0, 0);
    // The frame, the call, the frame and `ret`; then what is in use, twice.
    assert_eq!(length(Returns::None, none), 2 + 1 + 2);
    assert_eq!(length(Returns::None, keep(0xf0, 0)), 5 + 8);
    assert_eq!(length(Returns::None, keep(0xff, 0)), 21);
    assert_eq!(length(Returns::None, keep(0, 0x8001)), 5 + 2 + 4);
    assert_eq!(length(Returns::None, Keep::ALL), 21 + 2 + 32);
    // A result stays in x0, or in x0 and x1.
    assert_eq!(length(Returns::Int, Keep::ALL), 55);
    assert_eq!(length(Returns::Pair, Keep::ALL), 54);
    let code = thunk(9, Returns::None, none, Given::default());
    assert_eq!(code.relocs.len(), 1);
    assert_eq!(code.relocs[0].offset, 2 * 4);
    assert!(matches!(code.relocs[0].kind, RelocKind::Branch));
    assert!(matches!(code.relocs[0].target, Target::Sym(9)));
}

/// Two blocks that only lead to each other are a jump to itself, not nothing.
#[test]
fn a_loop_that_does_nothing() {
    expect(
        r#"
define void @wait(ptr %m, i32 %a) {
start:
  br label %one
one:
  br label %two
two:
  br label %one
}
"#,
        &[
            0x1400_0000, // b +0
        ],
    );
}

fn instructions(function: &str) -> Vec<u32> {
    let code = code(function);
    let words = code.bytes.chunks(4);
    words
        .map(|b| u32::from_le_bytes(b.try_into().expect("a word")))
        .collect()
}

/// A limit that takes two instructions is made once, in the block every later reader's ways
/// come through.
#[test]
fn a_limit_is_made_once() {
    let words = instructions(
        r#"
define i32 @limit(ptr %m, i32 %a, i32 %b, i32 %d) {
start:
  %c0 = icmp ugt i32 %a, 25165820
  br i1 %c0, label %slow, label %one
one:
  %p = getelementptr inbounds i8, ptr %m, i64 64
  store i32 %b, ptr %p
  %c1 = icmp ugt i32 %b, 25165820
  br i1 %c1, label %slow, label %two
two:
  %q = getelementptr inbounds i8, ptr %m, i64 128
  store i32 %d, ptr %q
  %c2 = icmp ugt i32 %d, 25165820
  br i1 %c2, label %slow, label %end
slow:
  ret i32 1
end:
  ret i32 0
}
"#,
    );
    // movk w, #0x17f, lsl #16
    let made = words.iter().filter(|&&w| w & !31 == 0x72a0_2fe0).count();
    assert_eq!(made, 1, "{words:08x?}");
}

/// Both halves of a pair of floats, byte-swapped as integers: the pair itself is swapped.
#[test]
fn both_lanes_are_the_vector() {
    let words = instructions(
        r#"
define void @pair(ptr %m) {
start:
  %v = load <2 x float>, ptr %m
  %a = extractelement <2 x float> %v, i32 0
  %b = extractelement <2 x float> %v, i32 1
  %x = bitcast float %a to i32
  %y = bitcast float %b to i32
  %s = insertelement <2 x i32> poison, i32 %x, i32 0
  %t = insertelement <2 x i32> %s, i32 %y, i32 1
  %p = getelementptr inbounds i8, ptr %m, i64 8
  store <2 x i32> %t, ptr %p
  ret void
}
"#,
    );
    assert_eq!(words.len(), 3, "{words:08x?}");
}

/// An offset an addition holds is added to the address there is, not to another copy of the
/// address with a constant of its own.
#[test]
fn small_offsets_stay_apart() {
    let words = instructions(
        r#"
define i32 @near(ptr %m, i32 %a) {
start:
  %x = add i32 %a, -2147483648
  %p = getelementptr inbounds i8, ptr %m, i64 8
  store i32 %x, ptr %p
  %y = add i32 %x, 8
  ret i32 %y
}
"#,
    );
    // eor, str, add, ret
    assert_eq!(words.len(), 4, "{words:08x?}");
}

/// A nested test of the other kind starts the chain of compares, wherever it stands.
#[test]
fn a_nested_test_comes_first() {
    let words = instructions(
        r#"
define i32 @span(ptr %m, i32 %a, i32 %b) {
start:
  %c = icmp eq i32 %b, 3
  %one = xor i32 %a, -2147483648
  %out1 = icmp ugt i32 %one, 4096
  %two = xor i32 %one, 268435456
  %out2 = icmp ugt i32 %two, 4096
  %outside = and i1 %out1, %out2
  %d = icmp eq i32 %b, 5
  %x = or i1 %c, %outside
  %y = or i1 %x, %d
  br i1 %y, label %slow, label %fast, !prof !5
fast:
  %at = select i1 %out1, i32 %two, i32 %one
  ret i32 %at
slow:
  ret i32 0
}
"#,
    );
    // cset
    let kept = words.iter().filter(|&&w| w & 0xffff_0fe0 == 0x1a9f_07e0);
    assert_eq!(kept.count(), 0, "{words:08x?}");
    // ccmp
    let chained = words.iter().filter(|&&w| w & 0x7fe0_0410 == 0x7a40_0000);
    assert_eq!(chained.count(), 3, "{words:08x?}");
}

/// Rounding what was widened from a computed single, with NaNs kept, gives that single.
/// A loaded one may be a signalling NaN, which the rounding would change.
#[test]
fn a_widened_result_is_not_rounded_again() {
    let narrow = |single: &str| {
        instructions(&format!(
            r#"
define i32 @round(ptr %m) {{
start:
  %x = load float, ptr %m
  %sum = fadd float %x, %x
  %dbl = fpext float {single} to double
  %bits = bitcast double %dbl to i64
  %magnitude = and i64 %bits, 9223372036854775807
  %nan = icmp ugt i64 %magnitude, 9218868437227405312
  %hi64 = lshr i64 %bits, 32
  %hi = trunc i64 %hi64 to i32
  %sign = and i32 %hi, -2147483648
  %lo64 = lshr i64 %bits, 29
  %lo = trunc i64 %lo64 to i32
  %frac = and i32 %lo, 8388607
  %payload = call i32 @llvm.umax.i32(i32 %frac, i32 1)
  %special = or i32 %sign, 2139095040
  %alt = or i32 %special, %payload
  %back = bitcast i64 %bits to double
  %flt = fptrunc double %back to float
  %norm = bitcast float %flt to i32
  %r = select i1 %nan, i32 %alt, i32 %norm
  ret i32 %r
}}
declare i32 @llvm.umax.i32(i32, i32)
"#
        ))
    };
    // ldr, fadd, fmov, ret
    let words = narrow("%sum");
    assert_eq!(words.len(), 4, "{words:08x?}");
    assert!(narrow("%x").len() > 8);
}

/// Of two values set into one lane only the last counts.
#[test]
fn a_lane_set_twice() {
    let set = |first: &str| {
        instructions(&format!(
            r#"
define void @lane(ptr %m, float %x, float %y) {{
start:
  %v = load <2 x float>, ptr %m
  %a = insertelement <2 x float> %v, float {first}, i32 1
  %b = insertelement <2 x float> %a, float %y, i32 1
  store <2 x float> %b, ptr %m
  ret void
}}
"#
        ))
    };
    // ldr, mov, str, ret
    assert_eq!(set("%x").len(), 4);
}

/// Many even branches in a row do not make a block rare: only an unlikely way does.
#[test]
fn deep_code_is_not_rare() {
    let mut text = String::from("define i32 @deep(ptr %m, i32 %a) {\nstart:\n  br label %b0\n");
    for n in 0..12 {
        text += &format!(
            "b{n}:\n  %t{n} = and i32 %a, {}\n  %c{n} = icmp eq i32 %t{n}, 0\n  br i1 %c{n}, label %b{}, label %end\n",
            1 << n,
            n + 1
        );
    }
    text += "b12:\n  %z = icmp eq i32 %a, 4096\n  br i1 %z, label %slow, label %end, !prof !5\nslow:\n  ret i32 1\nend:\n  ret i32 0\n}\n";
    let text = format!("{text}{DECLARED}");
    let parsed = parse::module(&text).expect("the text");
    let f = module::prepared(&parsed, 0).expect("the function");
    let freq = crate::cfg::frequencies(&f, &crate::cfg::Dom::new(&f, &f.preds()));
    // Each block but the one behind the unlikely branch.
    assert_eq!(freq.iter().filter(|&&x| x < 0.02).count(), 1, "{freq:?}");
}

/// The test after a load through the view is one instruction and a branch on its result.
/// Other constants keep the compare.
#[test]
fn the_test_of_a_view_load_needs_no_constant() {
    let compared = |ty: &str, mask: &str| {
        instructions(&format!(
            r#"
define i32 @mask(ptr %m, i64 %at) {{
start:
  %p = getelementptr inbounds i8, ptr %m, i64 %at
  %v = load {ty}, ptr %p
  %c = icmp eq {ty} %v, {mask}
  br i1 %c, label %slow, label %end
slow:
  ret i32 1
end:
  ret i32 0
}}
"#
        ))
    };
    let ones = |words: &[u32]| words.iter().position(|w| w & 0x7f80_0000 == 0x5200_0000);
    for (ty, mask, eor, branch) in [
        ("i32", "-505290271", 0x5203_cc00, 0x3400_0000), // eor w, w, #0xe1e1e1e1; cbz w
        ("i64", "-2170205185142300191", 0xd203_cc00, 0xb400_0000), // eor x, x, #0xe1e1…; cbz x
    ] {
        let words = compared(ty, mask);
        let at = ones(&words).expect("an exclusive or");
        assert_eq!(words[at] & !0x3ff, eor, "{words:08x?}");
        // On its result, whichever way is the straight one.
        assert_eq!(words[at + 1] & 0xfe00_0000, branch, "{words:08x?}");
        assert_eq!(words[at + 1] & 31, words[at] & 31, "{words:08x?}");
        // The value is loaded, compared and left: nothing makes the mask.
        assert!(
            words.iter().all(|w| w & 0x7f80_0000 != 0x5280_0000
                || w & !31 == 0x5280_0000
                || w & !31 == 0x5280_0020),
            "{words:08x?}"
        );
    }
    for mask in [
        "4095",
        "-16",
        "61440",
        "65535",
        "-65536",
        "67372036",
        "-2147483648",
    ] {
        assert_eq!(ones(&compared("i32", mask)), None, "{mask}");
    }
}

/// Every loop makes what follows it count for more, and a long row of them more than a weight
/// can hold.
#[test]
fn many_loops_in_a_row_do_not_overflow_the_weights() {
    let mut text = String::from(
        "define i32 @loops(ptr %m, i32 %a0, i32 %b0, i32 %n) {\nstart:\n  br label %l0\n",
    );
    for n in 0..60 {
        let from = if n == 0 {
            "start".to_owned()
        } else {
            format!("e{}", n - 1)
        };
        let next = n + 1;
        text.push_str(&format!(
            "l{n}:
  %x{n} = phi i32 [ %a{n}, %{from} ], [ %y{n}, %l{n} ]
  %y{n} = phi i32 [ %b{n}, %{from} ], [ %z{n}, %l{n} ]
  %z{n} = add i32 %x{n}, %y{n}
  %c{n} = icmp ult i32 %z{n}, %n
  br i1 %c{n}, label %l{n}, label %e{n}
e{n}:
  %a{next} = xor i32 %z{n}, %x{n}
  %b{next} = add i32 %y{n}, {next}
  br label %l{next}
"
        ));
    }
    text.push_str("l60:\n  %r = add i32 %a60, %b60\n  ret i32 %r\n}\n");
    assert!(!code(&text).bytes.is_empty());
}
