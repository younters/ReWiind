//! Random programs, run three ways: by an interpreter as parsed, by the interpreter after the
//! passes, and as machine code where the host is one we compile for. All must leave the same
//! memory, make the same calls and return the same value.
//!
//! `CODEGEN_SEEDS=from..to` runs other programs than the default ones, and
//! `CODEGEN_PRINT=1` prints each program's text.

mod interpret;
#[cfg(all(target_arch = "aarch64", unix))]
mod machine;
mod programs;

use crate::ir::{B, Func, Op, V};
use crate::{cfg, module, opt, parse, place, switch};
use interpret::{Interpreter, Outcome};

/// What a run leaves behind.
#[derive(Clone, PartialEq)]
struct End {
    result: u32,
    state: Vec<u64>,
    guest: Vec<u64>,
    calls: Vec<(usize, Vec<u64>)>,
}

/// Bytes of machine state the programs use, each kind in its own part so that the bits of a
/// NaN, which may differ, never reach an integer.
const INTS: usize = 2048;
const DOUBLES: usize = 3072;
const STATE: usize = 4096;
/// Where the state holds the address of guest memory.
const GUEST_AT: usize = STATE;
const GUEST: usize = 4096;

struct Memory {
    state: Vec<u64>,
    guest: Vec<u64>,
    calls: Vec<(usize, Vec<u64>)>,
}

struct Random(u64);

impl Random {
    fn new(seed: u64) -> Self {
        Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: usize) -> usize {
        ((self.next() >> 32) as usize * n) >> 32
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    fn of<T: Copy>(&mut self, list: &[T]) -> T {
        list[self.below(list.len())]
    }
    fn double(&mut self) -> f64 {
        match self.below(12) {
            0 => 0.0,
            1 => -0.0,
            2 => f64::NAN,
            3 => f64::INFINITY,
            4 => f64::MIN_POSITIVE / 8.0,
            5 => 3.0e9,
            6 => f64::from_bits(self.next()),
            _ => (self.next() as i32 as f64) / 1024.0,
        }
    }
    fn integer(&mut self) -> u64 {
        match self.below(4) {
            0 => self.next() & 0xff,
            1 => (self.next() as i8) as u64,
            2 => self.of(&[0, 1, 0x8000_0000, 0x7fff_ffff, u64::MAX, 1 << 63]),
            _ => self.next(),
        }
    }
}

impl Memory {
    fn new(random: &mut Random) -> Self {
        let mut state: Vec<u64> = (0..INTS / 8).map(|_| random.integer()).collect();
        state.extend(
            (INTS..DOUBLES)
                .step_by(8)
                .map(|_| random.double().to_bits()),
        );
        state.extend((DOUBLES..STATE).step_by(8).map(|_| {
            let mut lane = || u64::from((random.double() as f32).to_bits());
            lane() | lane() << 32
        }));
        state.extend([0; 2]);
        let guest: Vec<u64> = (0..GUEST / 8 + 2).map(|_| random.next()).collect();
        Memory {
            state,
            guest,
            calls: Vec::new(),
        }
    }
    fn copy(&self) -> Self {
        let mut guest = self.guest.clone();
        let mut state = self.state.clone();
        state[GUEST_AT / 8] = guest.as_mut_ptr() as u64;
        Memory {
            state,
            guest,
            calls: Vec::new(),
        }
    }
    fn end(mut self, result: u64) -> End {
        for bits in &mut self.state[INTS / 8..DOUBLES / 8] {
            *bits = plain(f64::from_bits(*bits));
        }
        for bits in &mut self.state[DOUBLES / 8..STATE / 8] {
            let lane = |b: u64| u64::from(plain_single(f32::from_bits(b as u32)));
            *bits = lane(*bits) | lane(*bits >> 32) << 32;
        }
        self.state.truncate(STATE / 8);
        End {
            result: result as u32,
            state: self.state,
            guest: self.guest,
            calls: self.calls,
        }
    }
}

/// The bits, with one pattern for every NaN.
fn plain(x: f64) -> u64 {
    if x.is_nan() { f64::NAN } else { x }.to_bits()
}
fn plain_single(x: f32) -> u32 {
    if x.is_nan() { f32::NAN } else { x }.to_bits()
}

/// What an outside function returns: x0, x1 and d0.
struct Returned {
    ints: [u64; 2],
    double: f64,
}

/// A stand-in for everything outside a program: notes the call, changes some of the state and
/// returns something that depends on what it was given.
fn outside(memory: &mut Memory, id: usize, ints: &[u64; 8], doubles: &[f64; 8]) -> Returned {
    let outside = &programs::OUTSIDE[id];
    let mut args = Vec::new();
    let (mut int, mut double) = (1, 0);
    for ty in outside.args {
        args.push(match *ty {
            "double" => {
                double += 1;
                plain(doubles[double - 1])
            }
            _ => {
                int += 1;
                ints[int - 1] & if *ty == "i32" { 0xffff_ffff } else { u64::MAX }
            }
        });
    }
    let mut random = Random::new(args.iter().fold(memory.calls.len() as u64 + 1, |a, b| {
        (a.rotate_left(9) ^ b).wrapping_mul(0x100_0000_01b3)
    }));
    memory.calls.push((id, args));
    for _ in 0..random.below(4) {
        let at = random.below(INTS / 8);
        memory.state[at] = random.integer();
    }
    let at = random.below(INTS / 4) * 4;
    match outside.ret {
        "{ ptr, i32 }" => Returned {
            ints: [memory.state.as_ptr() as u64 + at as u64, random.next()],
            double: random.double(),
        },
        _ => Returned {
            ints: [random.integer(), random.next()],
            double: random.double(),
        },
    }
}

/// Whether everything read that matters is made in some block the function reaches.
fn whole(f: &Func) -> Result<(), String> {
    let mut made = vec![false; f.insts.len()];
    let reached = f.rpo();
    for &b in &reached {
        let block = &f.blocks[b as usize];
        for &v in block.params.iter().chain(&block.insts) {
            made[v as usize] = true;
        }
    }
    let used = cfg::used_values(f, &reached);
    let mut missing = None;
    let mut read = |b: B, v: V| {
        if !made[v as usize] && (!f.at(v).pure() || f.at(v).arg_count() > 0) {
            missing = Some(format!("block {b} reads {v}, {:?}, made nowhere", f.at(v)));
        }
    };
    for &b in &reached {
        for &v in &f.blocks[b as usize].insts {
            if used[v as usize] {
                f.for_each_use(v, |a| read(b, a));
            }
        }
        f.for_each_term_use(b, |a| read(b, a));
    }
    missing.map_or(Ok(()), Err)
}

/// Whether something reads an undefined value, other than to replace it.
fn undefined(f: &Func) -> bool {
    let mut found = false;
    for b in f.rpo() {
        for &v in &f.blocks[b as usize].insts {
            let replaces = matches!(f.at(v).op, Op::SetLane | Op::Shuffle);
            f.for_each_use(v, |a| found |= !replaces && f.at(a).op == Op::Undef);
        }
        f.for_each_term_use(b, |a| found |= f.at(a).op == Op::Undef);
    }
    found
}

fn seeds() -> std::ops::Range<u64> {
    let set = std::env::var("CODEGEN_SEEDS").ok();
    let range = set.as_deref().and_then(|s| {
        let (from, to) = s.split_once("..")?;
        Some(from.parse().ok()?..to.parse().ok()?)
    });
    range.unwrap_or(1..240)
}

/// Runs the programs of `seeds` and returns how many runs were compared.
fn compare(seeds: std::ops::Range<u64>) -> Result<usize, String> {
    let mut compared = 0;
    for seed in seeds {
        let text = programs::module(&mut Random::new(seed));
        if std::env::var_os("CODEGEN_PRINT").is_some() {
            println!("; seed {seed}\n{text}");
        }
        compared += check(&text, seed, false).map_err(|e| format!("seed {seed}: {e}"))?;
    }
    Ok(compared)
}

/// Runs one program with several inputs. `strict` refuses one that reads undefined values.
fn check(text: &str, seed: u64, strict: bool) -> Result<usize, String> {
    let parsed = parse::module(text)?;
    let read = parsed.functions.iter();
    let read: Result<Vec<_>, _> = read.map(|s| parse::function(&parsed, s)).collect();
    let mut plain = Interpreter::new(&parsed.module, read?);
    let passed: Result<Vec<_>, String> = (0..parsed.functions.len())
        .map(|n| {
            let mut f = module::prepared(&parsed, n)?;
            whole(&f).map_err(|e| format!("as inlined: {e}"))?;
            if strict && undefined(&f) {
                return Err("undefined".into());
            }
            opt::optimize(&mut f);
            switch::lower(&mut f);
            whole(&f).map_err(|e| format!("optimized: {e}"))?;
            place::place(&mut f);
            whole(&f).map_err(|e| format!("placed: {e}"))?;
            Ok(f)
        })
        .collect();
    let mut passed = Interpreter::new(&parsed.module, passed?);
    #[cfg(all(target_arch = "aarch64", unix))]
    let code = machine::Loaded::new(text)?;
    let mut compared = 0;
    for run in 0..6 {
        let mut random = Random::new(seed << 8 | run);
        let start = Memory::new(&mut random);
        // The high halves of 32-bit arguments hold anything.
        let args: [u64; 6] = std::array::from_fn(|_| random.integer() ^ random.next() << 32);
        let go = |i: &mut Interpreter<'_>| {
            let mut memory = start.copy();
            match i.run("f0", &args, &mut memory) {
                Outcome::Done(result) => Ok(Some(memory.end(result))),
                Outcome::TooLong => Ok(None),
                Outcome::Wrong(what) => Err(what),
            }
        };
        let Some(want) = go(&mut plain)? else {
            continue;
        };
        let Some(got) = go(&mut passed)? else {
            return Err("the passes made it much longer".into());
        };
        same(&want, &got).map_err(|e| format!("run {run}, after the passes: {e}"))?;
        #[cfg(all(target_arch = "aarch64", unix))]
        {
            let got = code.run("f0", &args, start.copy())?;
            same(&want, &got).map_err(|e| format!("run {run}, compiled: {e}"))?;
        }
        compared += 1;
    }
    Ok(compared)
}

fn same(want: &End, got: &End) -> Result<(), String> {
    let first = |a: &[u64], b: &[u64]| (0..a.len()).find(|&n| a[n] != b[n]);
    if want.calls != got.calls {
        let n = want.calls.iter().zip(&got.calls).take_while(|c| c.0 == c.1);
        let n = n.count();
        return Err(format!(
            "call {n} is {:x?}, not {:x?}",
            got.calls.get(n),
            want.calls.get(n)
        ));
    }
    for (name, a, b) in [
        ("state", &want.state, &got.state),
        ("guest", &want.guest, &got.guest),
    ] {
        if let Some(n) = first(a, b) {
            return Err(format!("{name} {} is {:x}, not {:x}", n * 8, b[n], a[n]));
        }
    }
    if want.result != got.result {
        return Err(format!("returned {:x}, not {:x}", got.result, want.result));
    }
    Ok(())
}

#[test]
fn random_programs_agree() {
    // Each thread takes its own programs.
    let seeds = seeds();
    let threads = 4;
    let each = (seeds.end - seeds.start).div_ceil(threads);
    let results: Vec<_> = std::thread::scope(|scope| {
        let parts: Vec<_> = (0..threads)
            .map(|n| {
                let from = seeds.start + n * each;
                let part = from.min(seeds.end)..(from + each).min(seeds.end);
                scope.spawn(move || compare(part))
            })
            .collect();
        parts.into_iter().map(|p| p.join()).collect()
    });
    let mut compared = 0;
    for result in results {
        match result.expect("a thread panicked") {
            Ok(n) => compared += n,
            Err(e) => panic!("{e}"),
        }
    }
    println!("{compared} runs agree");
    let programs = (seeds.end - seeds.start) as usize;
    assert!(compared >= programs * 3, "only {compared} runs finished");
}

/// A rare helper saves what its callers hold: here one holds integers and one floats, each more
/// than the helper leaves alone, and it is also called through a third that is rare itself. It
/// may end in an outside call, after which a caller leaves early.
#[test]
fn rare_helpers_keep_what_any_caller_holds() {
    use std::fmt::Write;
    let mut text = String::new();
    for (name, ty, add, at) in [
        ("ints", "i32", "add", 0),
        ("longs", "i64", "xor", 256),
        ("doubles", "double", "fadd", INTS),
    ] {
        let size = if ty == "i32" { 4 } else { 8 };
        writeln!(text, "define hidden i32 @{name}(ptr noalias noundef nonnull %m, i32 noundef %a, double noundef %x) #0 {{\nstart:").expect("a string");
        for n in 0..12 {
            let at = at + n * size;
            writeln!(text, "  %p{n} = getelementptr inbounds i8, ptr %m, i64 {at}\n  %v{n} = load {ty}, ptr %p{n}, !tbaa !3").expect("a string");
        }
        text.push_str(
            "  %left = call i32 @helper(ptr %m, i32 poison, i32 %a, i32 7, double %x)
  %c = icmp ugt i32 %left, 1000
  br i1 %c, label %early, label %on, !prof !5
early:
  ret i32 %left
on:
",
        );
        // Each value moves on by one place, so a lost one shows.
        for n in 0..12 {
            let to = (n + 1) % 12;
            writeln!(
                text,
                "  %w{n} = {add} {ty} %v{n}, %v{to}\n  store {ty} %w{n}, ptr %p{n}, !tbaa !3"
            )
            .expect("a string");
        }
        text.push_str("  %r = call i32 @between(ptr %m, i32 %left)\n  ret i32 %r\n}\n");
    }
    text.push_str(
        r#"define i32 @f0(ptr noalias noundef nonnull %m, i32 noundef %a, i32 noundef %b, i32 noundef %c, i32 noundef %d, i32 noundef %e, i32 noundef %f) #0 {
start:
  %small = and i32 %a, 1023
  %x = sitofp i32 %b to double
  %r0 = call i32 @ints(ptr %m, i32 %small, double %x)
  %r1 = call i32 @doubles(ptr %m, i32 %c, double %x)
  %r2 = call i32 @longs(ptr %m, i32 %d, double %x)
  %s = add i32 %r0, %r1
  %t = add i32 %s, %r2
  ret i32 %t
}
define internal i32 @between(ptr %m, i32 %a) #1 {
start:
  %k = mul i32 %a, 77
  %l = xor i32 %k, 21
  %r = call i32 @helper(ptr %m, i32 poison, i32 %a, i32 3, double 0x3FF0000000000000)
  %s = add i32 %r, %l
  ret i32 %s
}
define internal i32 @helper(ptr %m, i32 %none, i32 %a, i32 %mask, double %x) #1 {
start:
  %p = getelementptr inbounds i8, ptr %m, i64 2304
  %y = load double, ptr %p, !tbaa !3
  %z = fmul double %x, %y
  %w = fadd double %z, %x
  store double %w, ptr %p, !tbaa !3
  %low = and i32 %a, %mask
  %c = icmp ult i32 %low, 2
  br i1 %c, label %quick, label %slow, !prof !6
quick:
  %u = add i32 %low, %mask
  ret i32 %u
slow:
  call void @rare_none(ptr %m, i64 5)
  %done = call i32 @rare_int(ptr %m, i32 %a, i32 %low)
  %v = xor i32 %done, %low
  ret i32 %v
}
declare i32 @rare_int(ptr, i32, i32) #1
declare void @rare_none(ptr, i64) #1
attributes #0 = { nounwind }
attributes #1 = { cold nounwind }
!0 = !{!"alchemii"}
!1 = !{!"machine", !0, i64 0}
!3 = !{!1, !1, i64 0}
!5 = !{!"branch_weights", i32 1, i32 4095}
!6 = !{!"branch_weights", i32 4095, i32 1}
"#,
    );
    let mut compared = 0;
    for seed in 1..40 {
        compared += check(&text, seed, false).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
    }
    assert!(compared > 200, "only {compared} runs finished");
}

/// Both parts of a function have a symbol, and together they are all of it.
#[test]
fn parts_have_symbols() {
    use object::{Object, ObjectSymbol};
    let text = r#"define i32 @f0(ptr noalias noundef nonnull %m, i32 noundef %a) #0 {
start:
  %q = icmp eq i32 %a, 0
  br i1 %q, label %rare, label %end, !prof !5
rare:
  store i32 %a, ptr %m, !tbaa !3
  br label %end
end:
  %x = load i32, ptr %m, !tbaa !3
  ret i32 %x
}
define i32 @f1(ptr noalias noundef nonnull %m) #0 {
start:
  %x = load i32, ptr %m, !tbaa !3
  ret i32 %x
}
attributes #0 = { nounwind }
!0 = !{!"alchemii"}
!1 = !{!"machine", !0, i64 0}
!3 = !{!1, !1, i64 0}
!5 = !{!"branch_weights", i32 1, i32 4095}
"#;
    let target = crate::Target::LinuxArm64;
    let made = module::compile(text, &crate::Options { target, want: None }).expect("the code");
    let file = object::File::parse(&*made.object).expect("an object");
    let part = |name| {
        let symbol = file.symbols().find(|s| s.name() == Ok(name));
        symbol.map(|s| (s.address(), s.size()))
    };
    let [f0, rare, f1] = ["f0", "f0.rare", "f1"].map(|n| part(n).expect(n));
    assert!(f0.0 < f1.0 && f1.0 < rare.0, "{f0:?} {f1:?} {rare:?}");
    assert_eq!(part("f1.rare"), None);
    let sizes = ["f0", "f1"].map(|n| made.compiled.iter().find(|c| c.0 == n).expect(n).1);
    assert_eq!([f0.1 + rare.1, f1.1], sizes.map(u64::from));
}

/// Rare code that tests a bit and goes back, with more code in between than such a test reaches
/// over.
#[test]
fn rare_code_tests_bits_far_away() {
    use std::fmt::Write;
    let mut text = String::from(
        r#"define i32 @f0(ptr noalias noundef nonnull %m, i32 noundef %a, i32 noundef %b, i32 noundef %c, i32 noundef %d, i32 noundef %e, i32 noundef %f) #0 {
start:
  %k = and i32 %a, 1
  %q = icmp eq i32 %k, 0
  br i1 %q, label %rare, label %on, !prof !5
rare:
  call void @rare_none(ptr %m, i64 5)
  %p = getelementptr inbounds i8, ptr %m, i64 64
  store i32 %b, ptr %p, !tbaa !3
  %t = and i32 %c, 1048576
  %u = icmp eq i32 %t, 0
  br i1 %u, label %on, label %other
other:
  call void @rare_none(ptr %m, i64 6)
  %v = and i32 %d, 8
  %w = icmp eq i32 %v, 0
  br i1 %w, label %end, label %on
on:
  %x = load i32, ptr %m, !tbaa !3
  %y = add i32 %x, %e
  store i32 %y, ptr %m, !tbaa !3
  br label %end
end:
  %z = load i32, ptr %m, !tbaa !3
  %r = xor i32 %z, %f
  ret i32 %r
}
declare void @rare_none(ptr, i64) #1
attributes #0 = { nounwind }
attributes #1 = { cold nounwind }
!0 = !{!"alchemii"}
!1 = !{!"machine", !0, i64 0}
!3 = !{!1, !1, i64 0}
!5 = !{!"branch_weights", i32 1, i32 4095}
"#,
    );
    for n in 0..40 {
        writeln!(
            text,
            "define hidden void @far{n}(ptr noalias noundef nonnull %m) #0 {{\nstart:"
        )
        .expect("a string");
        for k in 0..300 {
            writeln!(
                text,
                "  %p{k} = getelementptr inbounds i8, ptr %m, i64 {}\n  store i32 {}, ptr %p{k}, !tbaa !3",
                4 * k,
                77_777 * (k + 1)
            )
            .expect("a string");
        }
        text.push_str("  ret void\n}\n");
    }
    for seed in 1..20 {
        check(&text, seed, true).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
    }
}

/// Programs that once went wrong.
#[test]
fn old_failures() {
    let head = "define i32 @f0(ptr noalias noundef nonnull %m, i32 noundef %a, i32 noundef %b, \
                i32 noundef %c, i32 noundef %d, i32 noundef %e, i32 noundef %f) {\nstart:\n";
    let bodies = [
        // A constant with lanes that differ, where rules for scalars saw only the first.
        "  %x = load <2 x i64>, ptr %m
           %y = sub <2 x i64> %x, <i64 -72, i64 -14>
           %z = shl <2 x i64> %y, <i64 59, i64 59>
           store <2 x i64> %z, ptr %m
           ret i32 %a",
        // The `or` of two vectors, taken for a copy.
        "  %x = load <2 x i64>, ptr %m
           %y = shl <2 x i64> %x, <i64 36, i64 36>
           %z = or <2 x i64> %y, <i64 15, i64 68>
           store <2 x i64> %z, ptr %m
           ret i32 %a",
        // A field moved so far up that not all of it stays.
        "  %x = add i32 %a, %b
           %y = zext i32 %x to i64
           %z = shl i64 %y, 49
           store i64 %z, ptr %m
           ret i32 %a",
        // A loop whose only readers of a parameter are stores nothing reads.
        "  %s = alloca i32
           store i32 %a, ptr %s
           br label %l
         l:
           %i = phi i32 [ 0, %start ], [ %j, %l ]
           %v = load i32, ptr %s
           %j = add i32 %i, 1
           %w = add i32 %v, %j
           store i32 %w, ptr %s
           %c = icmp ult i32 %j, 5
           br i1 %c, label %l, label %o
         o:
           ret i32 %j",
        // A comparison left with nothing to choose: ways into it skipped what follows.
        "  %p = getelementptr inbounds i8, ptr %m, i64 8
           %x = load i32, ptr %p
           switch i32 %x, label %d [ i32 0, label %t i32 37, label %u ]
         d:
           %q = getelementptr inbounds i8, ptr %m, i64 176
           store <2 x i32> zeroinitializer, ptr %q
           br label %j
         t:
           br label %j
         u:
           br label %j
         j:
           %r = getelementptr inbounds i8, ptr %m, i64 7
           store i8 -74, ptr %r
           br label %l
         l:
           %i = phi i32 [ 0, %j ], [ %k, %l ]
           %y = phi i32 [ %x, %j ], [ 0, %l ]
           %k = add i32 %i, 1
           %c = icmp ult i32 %k, 6
           br i1 %c, label %l, label %o
         o:
           %s = getelementptr inbounds i8, ptr %m, i64 176
           %v = load <2 x i32>, ptr %p
           store <2 x i32> %v, ptr %s
           ret i32 %y",
    ];
    for (n, body) in bodies.iter().enumerate() {
        let compared = check(&format!("{head}{body}\n}}\n"), n as u64, true);
        assert_eq!(compared, Ok(6), "program {n}");
    }
}

/// Makes the program of seed `CODEGEN_REDUCE`, whose results differ, as short as it gets and
/// prints it. For looking into a failure: `cargo test ... reduce -- --ignored --nocapture`.
#[test]
#[ignore = "a tool, not a test"]
fn reduce() {
    let seed = std::env::var("CODEGEN_REDUCE").expect("CODEGEN_REDUCE is a seed");
    let seed = seed.parse().expect("CODEGEN_REDUCE is a seed");
    if let Ok(file) = std::env::var("CODEGEN_FILE") {
        let text = std::fs::read_to_string(file).expect("the file");
        // Other errors come from what the cuts broke.
        let differs = matches!(check(&text, seed, true), Err(e) if e.starts_with("run "));
        std::process::exit(if differs { 42 } else { 0 });
    }
    // In a process of its own: what is cut may leave a program that crashes.
    let file = std::env::temp_dir().join(format!("codegen-reduce-{}.ll", std::process::id()));
    let fails = |lines: &[String]| {
        std::fs::write(&file, lines.join("\n")).expect("the file");
        std::process::Command::new(std::env::current_exe().expect("this program"))
            .args(["reduce", "--ignored"])
            .env("CODEGEN_FILE", &file)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.code() == Some(42))
    };
    let text = programs::module(&mut Random::new(seed));
    let mut lines: Vec<String> = text
        .lines()
        .filter(|l| !l.contains("store") || !l.contains("poison"))
        .map(str::to_owned)
        .collect();
    assert!(fails(&lines), "it does not fail");
    let mut size = lines.len() / 2;
    let mut changed = true;
    while size > 1 || changed {
        changed = false;
        let mut at = 0;
        while at < lines.len() {
            let mut fewer = lines.clone();
            fewer.drain(at..(at + size).min(lines.len()));
            if fails(&fewer) {
                lines = fewer;
                changed = true;
                continue;
            }
            // A branch may go one way, and a value may be a number.
            let line = lines[at].clone();
            let mut simpler = Vec::new();
            if let Some(rest) = line.trim().strip_prefix("br i1 ") {
                for to in rest.split("label %").skip(1) {
                    let to = to.split([',', ' ']).next().unwrap_or("");
                    simpler.push(format!("  br label %{to}"));
                }
            }
            for other in simpler {
                let mut changed_line = lines.clone();
                changed_line[at] = other;
                if fails(&changed_line) {
                    lines = changed_line;
                    changed = true;
                    break;
                }
            }
            at += size;
        }
        size = (size / 2).max(1);
    }
    let _ = std::fs::remove_file(&file);
    println!(
        "{}\n{:?}",
        lines.join("\n"),
        check(&lines.join("\n"), seed, true)
    );
}
