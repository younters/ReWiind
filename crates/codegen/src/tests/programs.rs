//! Makes random modules in the text the native emitter prints: machine state and guest memory
//! behind tagged pointers, locals in `alloca`s, joins, bounded loops, switches, early exits,
//! tail calls, rare calls and helpers, and more live values than there are registers.

use super::{DOUBLES, GUEST, GUEST_AT, INTS, Random, STATE};
use std::fmt::Write;

/// A function outside the module. Its first argument, not listed, is the state.
pub struct Outside {
    pub name: &'static str,
    pub ret: &'static str,
    pub args: &'static [&'static str],
    cold: bool,
}

const fn outside(
    name: &'static str,
    ret: &'static str,
    args: &'static [&'static str],
    cold: bool,
) -> Outside {
    Outside {
        name,
        ret,
        args,
        cold,
    }
}

pub const OUTSIDE: &[Outside] = &[
    outside("call_int", "i32", &["i32", "i32", "i32"], false),
    outside("call_none", "void", &[], false),
    outside("call_long", "i64", &["i64", "i32"], false),
    outside("call_float", "double", &["double", "i32", "double"], false),
    outside("rare_int", "i32", &["i32", "i32"], true),
    outside("rare_none", "void", &["i64"], true),
    outside("rare_float", "double", &["double"], true),
    outside("rare_pair", "{ ptr, i32 }", &["i32"], true),
];

const HELPERS: &str = r#"
define internal i32 @help_mix(i32 %a, i32 %b) #2 {
start:
  %x = xor i32 %a, %b
  %y = call i32 @llvm.fshl.i32(i32 %x, i32 %x, i32 7)
  %z = add i32 %y, %a
  ret i32 %z
}
define internal i64 @help_swap(i64 %x) #2 {
start:
  %y = call i64 @llvm.bswap.i64(i64 %x)
  ret i64 %y
}
define internal <2 x i32> @help_pair(ptr %m, i64 %x) #2 {
start:
  %c = icmp ult i64 %x, 4096
  br i1 %c, label %small, label %large, !prof !5
small:
  %p = getelementptr inbounds i8, ptr %m, i64 64
  %l = load <2 x i32>, ptr %p, align 4, !tbaa !3
  br label %end
large:
  %b = bitcast i64 %x to <2 x i32>
  br label %end
end:
  %r = phi <2 x i32> [ %l, %small ], [ %b, %large ]
  ret <2 x i32> %r
}
define internal i32 @slow(ptr %m, i32 %a, i32 %b) #1 {
start:
  %c = icmp ugt i32 %a, %b
  br i1 %c, label %more, label %less
more:
  %x = call i32 @call_int(ptr %m, i32 %a, i32 %b, i32 3)
  %y = sub i32 %x, %b
  ret i32 %y
less:
  %p = getelementptr inbounds i8, ptr %m, i64 128
  store i32 %a, ptr %p, !tbaa !3
  %z = mul i32 %a, 25
  ret i32 %z
}
define internal i32 @many(ptr %m, i32 %a, i32 %b, i32 %c, i32 %d, i32 %e, i32 %f, i32 %g, i32 %h, i64 %i, i32 %j) #0 {
start:
  %p = getelementptr inbounds i8, ptr %m, i64 200
  store i64 %i, ptr %p, !tbaa !3
  %x = add i32 %a, %b
  %y = xor i32 %c, %d
  %z = sub i32 %e, %f
  %u = mul i32 %g, %h
  %v = add i32 %x, %y
  %w = xor i32 %z, %u
  %s = sub i32 %v, %w
  %t = add i32 %s, %j
  ret i32 %t
}
define internal i32 @give_up(ptr %m, i32 %a, i64 %time, double %x) #1 {
start:
  %low = and i32 %a, 3
  %c = icmp eq i32 %low, 0
  br i1 %c, label %quick, label %slow, !prof !6
quick:
  %p = getelementptr inbounds i8, ptr %m, i64 232
  %n = load i64, ptr %p, !tbaa !3
  %s = add i64 %n, %time
  store i64 %s, ptr %p, !tbaa !3
  ret i32 0
slow:
  %y = call double @rare_float(ptr %m, double %x)
  %q = getelementptr inbounds i8, ptr %m, i64 2064
  store double %y, ptr %q, !tbaa !3
  %done = call i32 @rare_int(ptr %m, i32 %a, i32 %low)
  ret i32 %done
}
define internal void @put_away(ptr %m, i64 %set, i32 %none, i32 %a, i32 %b, i32 %c, i32 %d, i32 %e, i32 %f, i32 %g, i32 %h, i32 %i, double %x, double %y) #1 {
start:
  %ab = xor i32 %a, %b
  %abc = add i32 %ab, %c
  %de = sub i32 %d, %e
  %p0 = getelementptr inbounds i8, ptr %m, i64 208
  %old = load i32, ptr %p0, !tbaa !3
  %bit = and i64 %set, 2
  %is = icmp ne i64 %bit, 0
  %new = select i1 %is, i32 %f, i32 %old
  store i32 %new, ptr %p0, !tbaa !3
  %at = and i32 %g, 7
  %at64 = zext i32 %at to i64
  %by = shl i64 %at64, 3
  %p1 = getelementptr inbounds i8, ptr %m, i64 %by
  %up = shl i32 %h, 6
  %field = ashr i32 %up, 20
  %sum = add i32 %field, %abc
  store i32 %sum, ptr %p1, !tbaa !3
  %z = fadd double %x, %y
  %c0 = icmp ugt i32 %de, %i
  br i1 %c0, label %more, label %end, !prof !5
more:
  %w = zext i32 %i to i64
  call void @rare_none(ptr %m, i64 %w)
  br label %end
end:
  %p2 = getelementptr inbounds i8, ptr %m, i64 2056
  store double %z, ptr %p2, !tbaa !3
  %p3 = getelementptr inbounds i8, ptr %m, i64 216
  store i32 %de, ptr %p3, !tbaa !3
  ret void
}
attributes #0 = { nounwind }
attributes #1 = { cold nounwind }
attributes #2 = { alwaysinline nounwind }
!0 = !{!"alchemii"}
!1 = !{!"machine", !0, i64 0}
!2 = !{!"guest", !0, i64 0}
!3 = !{!1, !1, i64 0}
!4 = !{!2, !2, i64 0}
!5 = !{!"branch_weights", i32 1, i32 4095}
!6 = !{!"branch_weights", i32 4095, i32 1}
"#;

const FUNCTIONS: usize = 3;
const LOCALS: &[(&str, &str)] = &[
    ("i32", "%r0"),
    ("i32", "%r1"),
    ("i32", "%r2"),
    ("i32", "%r3"),
    ("i32", "%lr"),
    ("i64", "%dirty"),
    ("i1", "%flag"),
    ("double", "%d0"),
    ("double", "%d1"),
    ("<2 x float>", "%p0"),
];
const TYPES: &[&str] = &[
    "i1",
    "i8",
    "i16",
    "i32",
    "i64",
    "float",
    "double",
    "<2 x float>",
    "<2 x double>",
    "<2 x i32>",
    "<2 x i64>",
];

pub fn module(random: &mut Random) -> String {
    let mut out = String::from("target triple = \"arm64-apple-macosx11.0.0\"\n");
    for o in OUTSIDE {
        let args: String = o.args.iter().map(|a| format!(", {a}")).collect();
        let group = u8::from(o.cold);
        writeln!(out, "declare {} @{}(ptr{args}) #{group}", o.ret, o.name).expect("a string");
    }
    out.push_str("declare i32 @llvm.fshl.i32(i32, i32, i32)\n");
    let numbers: Vec<String> = (0..8)
        .map(|_| format!("i32 {}", random.integer() as i32))
        .collect();
    writeln!(
        out,
        "@numbers = private unnamed_addr constant [8 x i32] [{}]\n\
         @targets = hidden constant [2 x ptr] [ptr @f1, ptr @f2]",
        numbers.join(", ")
    )
    .expect("a string");
    // Later functions are smaller, and are only called by earlier ones.
    for n in 0..FUNCTIONS {
        let size = [22, 10, 5][n] + random.below(12);
        out.push_str(&Maker::function(random, n, size));
    }
    out + HELPERS
}

struct Maker<'r> {
    random: &'r mut Random,
    out: String,
    next: u32,
    block: String,
    /// Values that can be read here.
    values: Vec<(&'static str, String)>,
    index: usize,
    loops: u32,
}

impl Maker<'_> {
    fn function(random: &mut Random, index: usize, size: usize) -> String {
        let mut m = Maker {
            random,
            out: String::new(),
            next: 0,
            block: "start".into(),
            values: Vec::new(),
            index,
            loops: 0,
        };
        let args = ["%a", "%b", "%c", "%d", "%e", "%f"];
        for a in args {
            m.values.push(("i32", a.into()));
        }
        for (ty, name) in LOCALS {
            m.line(format!("{name} = alloca {ty}"));
        }
        for (ty, name) in LOCALS {
            if m.random.chance(20) {
                m.line(format!("store {ty} poison, ptr {name}"));
            }
            let v = m.value(ty);
            m.line(format!("store {ty} {v}, ptr {name}"));
        }
        let g = m.make(
            "ptr",
            format!("getelementptr inbounds i8, ptr %m, i64 {GUEST_AT}"),
        );
        let g = m.make("i64", format!("load i64, ptr {g}, !tbaa !3"));
        m.line(format!("%mem = inttoptr i64 {g} to ptr"));
        // Not to be stored or compared: it differs between runs.
        m.values.retain(|v| v.0 != "ptr" && v.1 != g);
        if m.random.chance(40) {
            // More than fit in registers, all read at the end.
            let ty = m.random.of(&["i32", "i64", "double"]);
            let many: Vec<String> = (0..36)
                .map(|_| {
                    let p = m.state(ty);
                    m.make(ty, format!("load {ty}, ptr {p}, !tbaa !3"))
                })
                .collect();
            m.body(size, 0);
            for v in many {
                m.store(ty, v);
            }
        } else {
            m.body(size, 0);
        }
        m.leave();
        let linkage = if index == 0 { "" } else { "hidden " };
        let args = args.map(|a| format!(", i32 noundef {a}")).concat();
        format!(
            "define {linkage}i32 @f{index}(ptr noalias noundef nonnull %m{args}) #0 {{\nstart:\n{}}}\n",
            m.out
        )
    }

    fn line(&mut self, text: String) {
        self.out.push_str("  ");
        self.out.push_str(&text);
        self.out.push('\n');
    }
    fn name(&mut self) -> String {
        self.next += 1;
        format!("%v{}", self.next)
    }
    fn label(&mut self) -> String {
        self.next += 1;
        format!("l{}", self.next)
    }
    fn begin(&mut self, label: String) {
        writeln!(self.out, "{label}:").expect("a string");
        self.block = label;
    }
    fn make(&mut self, ty: &'static str, text: String) -> String {
        let name = self.name();
        self.line(format!("{name} = {text}"));
        self.values.push((ty, name.clone()));
        name
    }

    fn constant(&mut self, ty: &str) -> String {
        let n = self.random.integer();
        match ty {
            "i1" => self.random.of(&["true", "false"]).into(),
            "i8" => (n as i8).to_string(),
            "i16" => (n as i16).to_string(),
            "i32" => (n as i32).to_string(),
            "i64" => (n as i64).to_string(),
            // A float constant is written as the double of the same value.
            "float" => {
                let x = f64::from(self.random.double() as f32);
                format!("0x{:016X}", super::plain(x))
            }
            "double" => {
                let x = self.random.double();
                format!("0x{:016X}", super::plain(x))
            }
            _ => {
                let lane: &'static str = lane(ty);
                let (a, b) = (self.constant(lane), self.constant(lane));
                format!("<{lane} {a}, {lane} {b}>")
            }
        }
    }

    /// A value of this type: mostly one made before.
    fn value(&mut self, ty: &'static str) -> String {
        let of: Vec<usize> = (0..self.values.len())
            .filter(|&n| self.values[n].0 == ty)
            .collect();
        if !of.is_empty() && self.random.chance(85) {
            // Recent ones more often.
            let back = self.random.below(of.len()).min(self.random.below(of.len()));
            return self.values[of[of.len() - 1 - back]].1.clone();
        }
        if self.random.chance(35) {
            return self.constant(ty);
        }
        let from = |m: &mut Self, ty| m.value(ty);
        match ty {
            "i1" => {
                let (a, b) = (from(self, "i32"), self.constant("i32"));
                let cc = self.random.of(CONDITIONS);
                self.make(ty, format!("icmp {cc} i32 {a}, {b}"))
            }
            "i8" | "i16" => {
                let a = from(self, "i32");
                self.make(ty, format!("trunc i32 {a} to {ty}"))
            }
            "<2 x double>" => {
                let a = from(self, "<2 x float>");
                self.make(ty, format!("fpext <2 x float> {a} to {ty}"))
            }
            _ => {
                let p = self.state(ty);
                self.make(ty, format!("load {ty}, ptr {p}, !tbaa !3"))
            }
        }
    }

    /// An address in the part of the state that holds this type.
    fn state(&mut self, ty: &str) -> String {
        let (from, to, size) = match ty {
            "double" => (INTS, DOUBLES, 8),
            "<2 x double>" => (INTS, DOUBLES, 16),
            "float" => (DOUBLES, STATE, 4),
            "<2 x float>" => (DOUBLES, STATE, 8),
            "<2 x i64>" => (0, INTS, 16),
            "i64" | "<2 x i32>" => (0, INTS, 8),
            "i32" => (0, INTS, 4),
            "i16" => (0, INTS, 2),
            _ => (0, INTS, 1),
        };
        // Few places, so that accesses meet; now and then a far one.
        let places = (to - from) / size;
        let near = places.min(24);
        let places = if self.random.chance(85) { near } else { places };
        let at = from + size * self.random.below(places);
        let p = self.name();
        self.line(format!("{p} = getelementptr inbounds i8, ptr %m, i64 {at}"));
        p
    }

    /// An address in guest memory, of any alignment.
    fn guest(&mut self) -> String {
        let a = self.value("i32");
        let i = self.make("i32", format!("and i32 {a}, {}", GUEST - 1));
        let i = self.make("i64", format!("zext i32 {i} to i64"));
        let p = self.name();
        self.line(format!(
            "{p} = getelementptr inbounds i8, ptr %mem, i64 {i}"
        ));
        p
    }

    fn store(&mut self, ty: &'static str, v: String) {
        let p = self.state(ty);
        self.line(format!("store {ty} {v}, ptr {p}, !tbaa !3"));
    }

    /// The bits of a double, with one pattern for NaN.
    fn plain_bits(&mut self) -> String {
        let x = self.value("double");
        let c = self.make("i1", format!("fcmp uno double {x}, {x}"));
        let y = self.make(
            "double",
            format!("select i1 {c}, double 0x7FF8000000000000, double {x}"),
        );
        self.make("i64", format!("bitcast double {y} to i64"))
    }

    fn arithmetic(&mut self) {
        let r = self.random.below(46);
        match r {
            0..12 => {
                let ty = self.random.of(&["i32", "i32", "i32", "i64", "i64", "i1"]);
                let op = if ty == "i1" {
                    self.random.of(&["and", "or", "xor"])
                } else {
                    let ops = &["add", "sub", "and", "or", "xor", "mul", "add", "sub", "and"];
                    self.random.of(ops)
                };
                let (a, b) = (self.value(ty), self.value(ty));
                self.make(ty, format!("{op} {ty} {a}, {b}"));
            }
            12..17 => {
                let ty = self.random.of(&["i32", "i64"]);
                let bits = if ty == "i32" { 32 } else { 64 };
                let op = self.random.of(&["shl", "lshr", "ashr"]);
                let a = self.value(ty);
                let n = if self.random.chance(60) {
                    self.random.below(bits).to_string()
                } else {
                    let n = self.value(ty);
                    self.make(ty, format!("and {ty} {n}, {}", bits - 1))
                };
                self.make(ty, format!("{op} {ty} {a}, {n}"));
            }
            17..20 => {
                let ty = self.random.of(&["i32", "i64", "i8", "i16"]);
                let cc = self.random.of(CONDITIONS);
                let (a, b) = (self.value(ty), self.value(ty));
                self.make("i1", format!("icmp {cc} {ty} {a}, {b}"));
            }
            20 | 21 => {
                let ty = self.random.of(&["i32", "i64", "double", "i1", "i32"]);
                let c = self.value("i1");
                let (a, b) = (self.value(ty), self.value(ty));
                self.make(ty, format!("select i1 {c}, {ty} {a}, {ty} {b}"));
            }
            22..25 => {
                let (from, to) = self.random.of(&[
                    ("i32", "i64"),
                    ("i8", "i32"),
                    ("i16", "i32"),
                    ("i1", "i32"),
                    ("i1", "i64"),
                    ("i8", "i64"),
                ]);
                let op = if from == "i1" {
                    "zext"
                } else {
                    self.random.of(&["zext", "sext"])
                };
                let a = self.value(from);
                self.make(to, format!("{op} {from} {a} to {to}"));
            }
            25 => {
                let (from, to) = self.random.of(&[
                    ("i64", "i32"),
                    ("i32", "i16"),
                    ("i32", "i8"),
                    ("i64", "i16"),
                    ("i64", "i1"),
                ]);
                let a = self.value(from);
                self.make(to, format!("trunc {from} {a} to {to}"));
            }
            26 => {
                let ty = self.random.of(&["i32", "i64", "i16"]);
                let a = self.value(ty);
                self.make(ty, format!("call {ty} @llvm.bswap.{ty}({ty} {a})"));
            }
            27 => {
                let (a, n) = (self.value("i32"), self.random.below(32));
                let f = "@llvm.fshl.i32";
                self.make("i32", format!("call i32 {f}(i32 {a}, i32 {a}, i32 {n})"));
            }
            28 => {
                let op = self.random.of(&["ctlz", "cttz"]);
                let a = self.value("i32");
                self.make("i32", format!("call i32 @llvm.{op}.i32(i32 {a}, i1 false)"));
            }
            29 => {
                let op = self.random.of(&["udiv", "sdiv"]);
                let (a, b) = (self.value("i32"), self.value("i32"));
                let b = self.make("i32", format!("and i32 {b}, 65535"));
                let b = self.make("i32", format!("or i32 {b}, 1"));
                self.make("i32", format!("{op} i32 {a}, {b}"));
            }
            30 => {
                let (a, b, n) = (self.value("i64"), self.value("i64"), self.value("i64"));
                let n = self.make("i64", format!("and i64 {n}, 63"));
                let f = "@llvm.fshr.i64";
                self.make("i64", format!("call i64 {f}(i64 {a}, i64 {b}, i64 {n})"));
            }
            31..36 => {
                let ty = self
                    .random
                    .of(&["double", "double", "float", "<2 x float>"]);
                let op = self.random.of(&["fadd", "fsub", "fmul", "fdiv"]);
                let (a, b) = (self.value(ty), self.value(ty));
                self.make(ty, format!("{op} {ty} {a}, {b}"));
            }
            36 => {
                let (ty, suffix) = self.random.of(&[
                    ("double", "f64"),
                    ("float", "f32"),
                    ("<2 x float>", "v2f32"),
                ]);
                let (a, b, c) = (self.value(ty), self.value(ty), self.value(ty));
                self.make(
                    ty,
                    format!("call {ty} @llvm.fma.{suffix}({ty} {a}, {ty} {b}, {ty} {c})"),
                );
            }
            37 => {
                let ty = self.random.of(&["double", "float", "<2 x float>"]);
                let a = self.value(ty);
                self.make(ty, format!("fneg {ty} {a}"));
                let a = self.value("double");
                self.make("double", format!("call double @llvm.fabs.f64(double {a})"));
            }
            38 | 39 => {
                let ty = self.random.of(&["double", "double", "float"]);
                let conditions = &[
                    "olt", "ogt", "oeq", "oge", "ole", "une", "uno", "ord", "ult",
                ];
                let cc = self.random.of(conditions);
                let (a, b) = (self.value(ty), self.value(ty));
                self.make("i1", format!("fcmp {cc} {ty} {a}, {b}"));
            }
            40 => {
                let (op, from, to) = self.random.of(&[
                    ("fpext", "float", "double"),
                    ("fptrunc", "double", "float"),
                    ("fpext", "<2 x float>", "<2 x double>"),
                    ("fptrunc", "<2 x double>", "<2 x float>"),
                    ("sitofp", "i32", "double"),
                    ("bitcast", "<2 x i64>", "<2 x double>"),
                ]);
                let a = self.value(from);
                self.make(to, format!("{op} {from} {a} to {to}"));
            }
            41 => {
                let a = self.value("double");
                self.make(
                    "i32",
                    format!("call i32 @llvm.fptosi.sat.i32.f64(double {a})"),
                );
                self.plain_bits();
            }
            42 => {
                let ty = self.random.of(&["<2 x float>", "<2 x i64>", "<2 x i32>"]);
                let lane = lane(ty);
                let (a, n) = (self.value(ty), self.random.below(2));
                let x = self.make(lane, format!("extractelement {ty} {a}, i32 {n}"));
                let b = if self.random.chance(40) {
                    self.value(lane)
                } else {
                    x
                };
                let n = self.random.below(2);
                self.make(ty, format!("insertelement {ty} {a}, {lane} {b}, i32 {n}"));
            }
            43 => {
                let ty = self.random.of(&["<2 x float>", "<2 x i64>"]);
                let lane = lane(ty);
                let a = self.value(lane);
                let one = self.name();
                self.line(format!(
                    "{one} = insertelement {ty} poison, {lane} {a}, i32 0"
                ));
                let mask = "<2 x i32> zeroinitializer";
                self.make(ty, format!("shufflevector {ty} {one}, {ty} poison, {mask}"));
                let (a, b) = (self.value(ty), self.value(ty));
                let (i, j) = (self.random.below(4), self.random.below(4));
                self.make(
                    ty,
                    format!("shufflevector {ty} {a}, {ty} {b}, <2 x i32> <i32 {i}, i32 {j}>"),
                );
            }
            44 => {
                let ty = "<2 x i64>";
                let op = self.random.of(&["and", "or", "add", "sub"]);
                let (a, n) = (self.value(ty), self.constant(ty));
                let x = self.make(ty, format!("{op} {ty} {a}, {n}"));
                let op = self.random.of(&["shl", "lshr"]);
                let n = self.random.below(64);
                let m = if self.random.chance(70) {
                    n
                } else {
                    self.random.below(64)
                };
                self.make(ty, format!("{op} {ty} {x}, <i64 {n}, i64 {m}>"));
            }
            _ => {
                let ty = "<2 x i64>";
                let (a, b) = (self.value(ty), self.value(ty));
                let mask = self.name();
                self.line(format!("{mask} = icmp eq {ty} {a}, {b}"));
                let f = self.random.of(&["and", "or"]);
                self.make(
                    "i1",
                    format!("call i1 @llvm.vector.reduce.{f}.v2i1(<2 x i1> {mask})"),
                );
            }
        }
    }

    fn call(&mut self) {
        match self.random.below(12) {
            n @ 0..8 => {
                let o = &OUTSIDE[n];
                let args: String = o
                    .args
                    .iter()
                    .map(|ty| {
                        let v = self.value(ty);
                        format!(", {ty} {v}")
                    })
                    .collect();
                let text = format!("call {} @{}(ptr %m{args})", o.ret, o.name);
                match o.ret {
                    "void" => self.line(text),
                    "{ ptr, i32 }" => {
                        let pair = self.name();
                        self.line(format!("{pair} = {text}"));
                        let p = self.name();
                        self.line(format!("{p} = extractvalue {} {pair}, 0", o.ret));
                        self.make("i32", format!("extractvalue {} {pair}, 1", o.ret));
                        self.make("i1", format!("icmp ne ptr {p}, null"));
                        self.make("i32", format!("load i32, ptr {p}, !tbaa !3"));
                    }
                    ret => {
                        self.make(ret, text);
                    }
                }
            }
            8 => {
                let (a, b) = (self.value("i32"), self.value("i32"));
                let f = self.random.of(&["help_mix(", "slow(ptr %m, "]);
                self.make("i32", format!("call i32 @{f}i32 {a}, i32 {b})"));
            }
            9 => {
                let a = self.value("i64");
                self.make("i64", format!("call i64 @help_swap(i64 {a})"));
                self.make(
                    "<2 x i32>",
                    format!("call <2 x i32> @help_pair(ptr %m, i64 {a})"),
                );
            }
            10 => {
                let args: String = (0..8)
                    .map(|_| format!(", i32 {}", self.value("i32")))
                    .collect();
                let (i, j) = (self.value("i64"), self.value("i32"));
                if self.random.chance(30) {
                    let x = self.value("double");
                    self.make(
                        "i32",
                        format!("call i32 @give_up(ptr %m, i32 {j}, i64 {i}, double {x})"),
                    );
                    return;
                }
                if self.random.chance(50) {
                    let (k, x, y) = (
                        self.value("i32"),
                        self.value("double"),
                        self.value("double"),
                    );
                    writeln!(
                        self.out,
                        "  call void @put_away(ptr %m, i64 {i}, i32 poison{args}, i32 {k}, double {x}, double {y})"
                    )
                    .expect("a string");
                    return;
                }
                self.make(
                    "i32",
                    format!("call i32 @many(ptr %m{args}, i64 {i}, i32 {j})"),
                );
            }
            _ => self.call_next("call"),
        }
    }

    /// Calls a later function, by name or through the table.
    fn call_next(&mut self, how: &str) {
        let args: String = (0..6)
            .map(|_| format!(", i32 {}", self.value("i32")))
            .collect();
        if self.index == 0 && how == "call" && self.random.chance(30) {
            let i = self.value("i32");
            let i = self.make("i32", format!("and i32 {i}, 1"));
            let i = self.make("i64", format!("zext i32 {i} to i64"));
            let p = self.name();
            self.line(format!(
                "{p} = getelementptr inbounds [2 x ptr], ptr @targets, i64 0, i64 {i}"
            ));
            let f = self.name();
            self.line(format!("{f} = load ptr, ptr {p}"));
            self.make("i32", format!("call i32 {f}(ptr %m{args})"));
        } else if self.index + 1 < FUNCTIONS {
            let to = self.index + 1 + self.random.below(FUNCTIONS - self.index - 1);
            self.make("i32", format!("{how} i32 @f{to}(ptr %m{args})"));
        }
    }

    /// Ends the block by leaving the function.
    fn leave(&mut self) {
        let last = self.random.below(4);
        if last == 0 && self.index + 1 < FUNCTIONS {
            self.call_next("musttail call");
            let (_, v) = self.values.last().expect("the call").clone();
            self.line(format!("ret i32 {v}"));
            return;
        }
        for (ty, name) in LOCALS {
            if *ty != "i1" && self.random.chance(60) {
                let v = self.make(ty, format!("load {ty}, ptr {name}"));
                self.store(ty, v);
            }
        }
        let v = self.value("i32");
        self.line(format!("ret i32 {v}"));
    }

    fn body(&mut self, size: usize, depth: usize) {
        for _ in 0..size {
            match self.random.below(if depth < 3 { 100 } else { 88 }) {
                0..45 => self.arithmetic(),
                45..54 => {
                    let ty = self.random.of(TYPES);
                    let v = self.value(ty);
                    if ty != "i1" {
                        self.store(ty, v);
                    }
                }
                54..61 => {
                    let ty = self
                        .random
                        .of(&["i32", "i32", "i16", "i8", "i64", "<2 x i32>"]);
                    let p = self.guest();
                    if self.random.chance(50) {
                        self.make(ty, format!("load {ty}, ptr {p}, align 1, !tbaa !4"));
                    } else {
                        let v = self.value(ty);
                        self.line(format!("store {ty} {v}, ptr {p}, align 1, !tbaa !4"));
                    }
                }
                61..66 => {
                    let ty = self
                        .random
                        .of(&["i32", "i64", "double", "<2 x float>", "<2 x i64>"]);
                    let p = self.state(ty);
                    self.make(ty, format!("load {ty}, ptr {p}, !tbaa !3"));
                }
                66..78 => {
                    let (ty, name) = self.random.of(LOCALS);
                    if self.random.chance(50) {
                        self.make(ty, format!("load {ty}, ptr {name}"));
                    } else {
                        let v = self.value(ty);
                        self.line(format!("store {ty} {v}, ptr {name}"));
                    }
                }
                78..80 => {
                    let i = self.value("i32");
                    let i = self.make("i32", format!("and i32 {i}, 7"));
                    let i = self.make("i64", format!("zext i32 {i} to i64"));
                    let p = self.name();
                    self.line(format!(
                        "{p} = getelementptr inbounds [8 x i32], ptr @numbers, i64 0, i64 {i}"
                    ));
                    self.make("i32", format!("load i32, ptr {p}"));
                }
                80..85 => self.call(),
                85..88 => {
                    // An early way out.
                    let c = self.value("i1");
                    let (out, on) = (self.label(), self.label());
                    let weight = self.random.of(&["", ", !prof !5"]);
                    self.line(format!("br i1 {c}, label %{out}, label %{on}{weight}"));
                    let count = self.values.len();
                    self.begin(out);
                    self.leave();
                    self.values.truncate(count);
                    self.begin(on);
                }
                88..94 => self.branch(depth),
                94..96 => self.switch(depth),
                _ => self.repeat(depth),
            }
        }
    }

    /// Runs `body` in a block of its own and returns where it ends and values to join.
    fn arm(
        &mut self,
        label: String,
        types: &[&'static str],
        depth: usize,
    ) -> (String, Vec<String>) {
        let count = self.values.len();
        self.begin(label);
        let size = self.random.below(7);
        self.body(size, depth + 1);
        let values = types.iter().map(|ty| self.value(ty)).collect();
        self.values.truncate(count);
        (self.block.clone(), values)
    }

    fn types(&mut self) -> Vec<&'static str> {
        let count = self.random.below(4);
        (0..count)
            .map(|_| {
                let types = &[
                    "i32",
                    "i32",
                    "i64",
                    "double",
                    "i1",
                    "<2 x float>",
                    "<2 x i64>",
                ];
                self.random.of(types)
            })
            .collect()
    }

    fn join(&mut self, label: String, types: &[&'static str], arms: &[(String, Vec<String>)]) {
        self.begin(label);
        for (n, &ty) in types.iter().enumerate() {
            let from: Vec<String> = arms
                .iter()
                .map(|(block, values)| format!("[ {}, %{block} ]", values[n]))
                .collect();
            self.make(ty, format!("phi {ty} {}", from.join(", ")));
        }
    }

    fn branch(&mut self, depth: usize) {
        let c = self.value("i1");
        let types = self.types();
        let (yes, end) = (self.label(), self.label());
        let weight = self.random.of(&["", "", ", !prof !5", ", !prof !6"]);
        if self.random.chance(40) {
            // One arm only.
            let around: Vec<String> = types.iter().map(|ty| self.value(ty)).collect();
            let from = self.block.clone();
            self.line(format!("br i1 {c}, label %{yes}, label %{end}{weight}"));
            let arm = self.arm(yes, &types, depth);
            self.line(format!("br label %{end}"));
            self.join(end, &types, &[(from, around), arm]);
        } else {
            let no = self.label();
            self.line(format!("br i1 {c}, label %{yes}, label %{no}{weight}"));
            let a = self.arm(yes, &types, depth);
            self.line(format!("br label %{end}"));
            let b = self.arm(no, &types, depth);
            self.line(format!("br label %{end}"));
            self.join(end, &types, &[a, b]);
        }
    }

    fn switch(&mut self, depth: usize) {
        let v = self.value("i32");
        let dense = self.random.chance(60);
        let v = if dense {
            self.make("i32", format!("and i32 {v}, 7"))
        } else {
            v
        };
        let types = self.types();
        let count = 1 + self.random.below(7);
        let end = self.label();
        let labels: Vec<String> = (0..count + 1).map(|_| self.label()).collect();
        let step = if dense { 1 } else { 37 };
        let cases: String = labels[1..]
            .iter()
            .enumerate()
            .map(|(n, l)| format!("i32 {}, label %{l} ", n * step))
            .collect();
        self.line(format!("switch i32 {v}, label %{} [ {cases}]", labels[0]));
        let mut arms = Vec::new();
        for label in labels {
            arms.push(self.arm(label, &types, depth));
            self.line(format!("br label %{end}"));
        }
        self.join(end, &types, &arms);
    }

    fn repeat(&mut self, depth: usize) {
        if self.loops >= 2 {
            return self.branch(depth);
        }
        self.loops += 1;
        let types = self.types();
        let first: Vec<String> = types.iter().map(|ty| self.value(ty)).collect();
        let from = self.block.clone();
        let (head, end) = (self.label(), self.label());
        self.line(format!("br label %{head}"));
        let before = std::mem::take(&mut self.out);
        let count = self.values.len();
        let counter = self.name();
        self.values.push(("i32", counter.clone()));
        let names: Vec<String> = types.iter().map(|_| self.name()).collect();
        for (ty, name) in types.iter().zip(&names) {
            self.values.push((ty, name.clone()));
        }
        self.block = head.clone();
        let size = 2 + self.random.below(8);
        self.body(size, depth + 1);
        let last: Vec<String> = types.iter().map(|ty| self.value(ty)).collect();
        let on = self.make("i32", format!("add i32 {counter}, 1"));
        let times = 1 + self.random.below(6);
        let c = self.make("i1", format!("icmp ult i32 {on}, {times}"));
        self.line(format!("br i1 {c}, label %{head}, label %{end}"));
        let latch = self.block.clone();
        let body = std::mem::replace(&mut self.out, before);
        self.begin(head);
        self.line(format!(
            "{counter} = phi i32 [ 0, %{from} ], [ {on}, %{latch} ]"
        ));
        for (n, ty) in types.iter().enumerate() {
            self.line(format!(
                "{} = phi {ty} [ {}, %{from} ], [ {}, %{latch} ]",
                names[n], first[n], last[n]
            ));
        }
        self.out.push_str(&body);
        // What the loop made can be read after it only through what it carries.
        self.values.truncate(count);
        self.begin(end);
        self.values.push(("i32", counter));
        for (ty, name) in types.iter().zip(names) {
            self.values.push((ty, name));
        }
        self.loops -= 1;
    }
}

const CONDITIONS: &[&str] = &[
    "eq", "ne", "ult", "ule", "ugt", "uge", "slt", "sle", "sgt", "sge",
];

fn lane(ty: &str) -> &'static str {
    match ty {
        "<2 x float>" => "float",
        "<2 x double>" => "double",
        "<2 x i32>" => "i32",
        _ => "i64",
    }
}
