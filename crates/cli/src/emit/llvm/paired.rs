//! A version of a straight-line batch for directly mapped MEM1 and widened singles.
//! All checks precede the first guest effect. The ordinary lowering handles every miss.

use super::*;
use std::collections::BTreeMap;
use std::ops::Range;

pub(super) const DECLARATIONS: &str = r#"
declare float @llvm.fma.f32(float, float, float)
declare <2 x float> @llvm.fma.v2f32(<2 x float>, <2 x float>, <2 x float>)
declare <2 x i32> @llvm.bswap.v2i32(<2 x i32>)
"#;

pub(super) const WIDEN_PAIR: &str = r#"
define internal <2 x i64> @widen_pair(<2 x i32> %bits) #2 {
  %f = bitcast <2 x i32> %bits to <2 x float>
  %wide = fpext <2 x float> %f to <2 x double>
  %normal = bitcast <2 x double> %wide to <2 x i64>
  %e = and <2 x i32> %bits, <i32 2139095040, i32 2139095040>
  %special = icmp eq <2 x i32> %e, <i32 2139095040, i32 2139095040>
  %sign = and <2 x i32> %bits, <i32 -2147483648, i32 -2147483648>
  %sign64 = zext <2 x i32> %sign to <2 x i64>
  %s = shl <2 x i64> %sign64, <i64 32, i64 32>
  %frac = and <2 x i32> %bits, <i32 8388607, i32 8388607>
  %frac64 = zext <2 x i32> %frac to <2 x i64>
  %payload = shl <2 x i64> %frac64, <i64 29, i64 29>
  %nan0 = or <2 x i64> %s, <i64 9218868437227405312, i64 9218868437227405312>
  %nan = or <2 x i64> %nan0, %payload
  %result = select <2 x i1> %special, <2 x i64> %nan, <2 x i64> %normal
  ret <2 x i64> %result
}
"#;

/// A constant or an entry GPR plus a displacement, with guest wrapping.
#[derive(Clone, Copy)]
struct Ea {
    root: Option<u8>,
    displacement: i32,
}

impl Ea {
    fn add(self, displacement: u32) -> Self {
        Self {
            displacement: self.displacement.wrapping_add(displacement as i32),
            ..self
        }
    }
}

fn include(span: &Option<Range<i32>>, access: Range<i32>) -> Option<Range<i32>> {
    let combined = match span {
        Some(span) => span.start.min(access.start)..span.end.max(access.end),
        None => access,
    };
    // This span touches at most two copy lines and at most two watched-map bytes.
    (i64::from(combined.end) - i64::from(combined.start) <= 128).then_some(combined)
}

#[derive(Default)]
struct Footprint {
    span: Option<Range<i32>>,
    loads: Option<Range<i32>>,
    stores: Option<Range<i32>>,
}

#[derive(Clone, Copy)]
enum Step {
    Gpr(u8, Ea),
    Memory(Transfer, Ea),
    Float(Float),
}

#[derive(Default)]
pub(super) struct Plan {
    steps: Vec<Step>,
    footprints: BTreeMap<Option<u8>, Footprint>,
    gqrs: [u32; 8],
    arithmetic: usize,
    exact: usize,
    quantized: usize,
}

enum Arithmetic {
    Binary(&'static str, (u8, Option<u32>), (u8, Option<u32>)),
    Product {
        left: u8,
        right: (u8, Option<u32>),
        addend: Option<(u8, bool)>,
    },
}

// A pair normally uses both lanes. Scalar operands and ps_sum name one lane.
fn arithmetic(op: Float) -> Option<Arithmetic> {
    use FloatOp::*;
    let Float { a, b, c, .. } = op;
    Some(match op.op {
        Add | Sub | Div | Sum(_) => {
            let instruction = match op.op {
                Sub => "fsub",
                Div => "fdiv",
                _ => "fadd",
            };
            let sum = matches!(op.op, Sum(_));
            Arithmetic::Binary(instruction, (a, sum.then_some(0)), (b, sum.then_some(1)))
        }
        Mul | MulScalar(_) | Madd | Msub | MaddScalar(_) => {
            let lane = match op.op {
                MulScalar(i) | MaddScalar(i) => Some(u32::from(i)),
                _ => None,
            };
            Arithmetic::Product {
                left: a,
                right: (c, lane),
                addend: matches!(op.op, Madd | Msub | MaddScalar(_)).then_some((b, op.op == Msub)),
            }
        }
        _ => return None,
    })
}

impl Plan {
    pub(super) fn find(ops: &[Instruction]) -> Option<(usize, Self)> {
        if ops.iter().any(|ins| {
            matches!(
                ins.op,
                Op::Memory(Transfer {
                    kind: TransferKind::Quantized { .. },
                    ..
                })
            )
        }) {
            ops.iter().enumerate().find_map(|(start, ins)| {
                if !matches!(ins.op, Op::Assign(_) | Op::Memory(_)) {
                    return None;
                }
                let plan = Self::scan(&ops[start..]);
                (plan.arithmetic >= 2 && plan.quantized != 0).then_some((start, plan))
            })
        } else {
            None
        }
    }

    pub(super) fn len(&self) -> usize {
        self.steps.len()
    }

    fn scan(ops: &[Instruction]) -> Self {
        let mut plan = Self::default();
        let mut gpr: [Ea; 32] = std::array::from_fn(|reg| Ea {
            root: Some(reg as u8),
            displacement: 0,
        });
        let mut single = [[false; 2]; 32];
        for ins in ops {
            let step = match ins.op {
                Op::Assign(Assign {
                    op: Alu::Add,
                    dst,
                    a,
                    b: Value::Imm(immediate),
                    carry_in: false,
                    carry_out: false,
                    overflow: false,
                    record: false,
                }) => {
                    let ea = match a {
                        Value::Reg(reg) => gpr[reg as usize].add(immediate),
                        Value::Imm(value) => Ea {
                            root: None,
                            displacement: value.wrapping_add(immediate) as i32,
                        },
                        Value::Carry => break,
                    };
                    gpr[dst as usize] = ea;
                    Step::Gpr(dst, ea)
                }
                Op::Memory(op) => {
                    let Value::Imm(displacement) = op.address.offset else {
                        break;
                    };
                    let width = match op.kind {
                        TransferKind::Quantized { single, .. } => {
                            if single {
                                4
                            } else {
                                8
                            }
                        }
                        TransferKind::Float(4) if !op.store => 4,
                        TransferKind::Float(8) => 8,
                        TransferKind::Unsigned(4) if op.store => 4,
                        _ => break,
                    };
                    let ea = op
                        .address
                        .base
                        .map_or(
                            Ea {
                                root: None,
                                displacement: 0,
                            },
                            |base| gpr[base as usize],
                        )
                        .add(displacement);
                    if ea.displacement & 3 != 0 {
                        break;
                    }
                    let Some(end) = ea.displacement.checked_add(width) else {
                        break;
                    };
                    let footprint = plan.footprints.entry(ea.root).or_default();
                    let access = ea.displacement..end;
                    let Some(span) = include(&footprint.span, access.clone()) else {
                        break;
                    };
                    footprint.span = Some(span);
                    let direction = if op.store {
                        &mut footprint.stores
                    } else {
                        &mut footprint.loads
                    };
                    *direction = include(direction, access);
                    if let TransferKind::Quantized { gqr, .. } = op.kind {
                        plan.gqrs[gqr as usize] |= if op.store { 7 } else { 7 << 16 };
                        plan.quantized += 1;
                    }
                    if !op.store {
                        let dst = &mut single[op.register as usize];
                        match op.kind {
                            TransferKind::Float(8) => {
                                dst[0] = false;
                            }
                            _ => {
                                *dst = [true; 2];
                            }
                        }
                    }
                    if op.update {
                        gpr[op.address.base.expect("update has a base") as usize] = ea;
                    }
                    Step::Memory(op, ea)
                }
                Op::Float(op) if !op.record => {
                    let lane = |r: u8, i: u32| single[r as usize][i as usize];
                    let pair = op.precision == Precision::Pair;
                    let result = match op.op {
                        FloatOp::Move | FloatOp::Abs | FloatOp::Neg | FloatOp::Nabs => {
                            plan.exact += 1;
                            [
                                lane(op.b, 0),
                                if pair { lane(op.b, 1) } else { lane(op.dst, 1) },
                            ]
                        }
                        FloatOp::Merge(a, b) if pair => {
                            plan.exact += 1;
                            [lane(op.a, u32::from(a)), lane(op.b, u32::from(b))]
                        }
                        _ if op.precision != Precision::Double => {
                            let has = |(r, lane): (u8, Option<u32>)| {
                                let require = |lane: usize| single[usize::from(r)][lane];
                                match lane {
                                    Some(i) => require(i as usize),
                                    None => require(0) && (!pair || require(1)),
                                }
                            };
                            match arithmetic(op) {
                                Some(Arithmetic::Binary(_, a, b)) if has(a) && has(b) => {}
                                Some(Arithmetic::Product {
                                    left,
                                    right,
                                    addend,
                                }) if has((left, None))
                                    && has(right)
                                    && addend.is_none_or(|(r, _)| has((r, None))) => {}
                                _ => break,
                            }
                            plan.arithmetic += 1;
                            match op.op {
                                FloatOp::Sum(0) => [true, lane(op.c, 1)],
                                FloatOp::Sum(1) => [lane(op.c, 0), true],
                                _ => [true; 2],
                            }
                        }
                        _ => break,
                    };
                    single[op.dst as usize] = result;
                    Step::Float(op)
                }
                _ => break,
            };
            plan.steps.push(step);
        }
        plan
    }

    pub(super) fn emit(&self, f: &mut Func<'_>, fallback: &str) {
        let fpscr = f.mload("i32", f.lay.fpscr);
        let controls = val!(f, "and i32 {fpscr}, 251");
        let mut bad = f.nonzero(&controls);
        let msr = f.mload("i32", f.lay.msr);
        let fp = val!(f, "and i32 {msr}, {}", c32(MSR_FP));
        let off = val!(f, "icmp eq i32 {fp}, 0");
        bad = val!(f, "or i1 {bad}, {off}");
        let hid2 = f.mload("i32", f.lay.spr + 4 * 920);
        let pse = val!(f, "and i32 {hid2}, {}", c32(HID2_PSE));
        let off = val!(f, "icmp eq i32 {pse}, 0");
        bad = val!(f, "or i1 {bad}, {off}");
        let mut kinds = "0".to_owned();
        for (gqr, &mask) in self.gqrs.iter().enumerate().filter(|(_, mask)| **mask != 0) {
            // The scale fields are ignored for type zero.
            let control = f.mload("i32", f.lay.spr + 4 * (912 + gqr as u32));
            let kind = val!(f, "and i32 {control}, {mask}");
            kinds = val!(f, "or i32 {kinds}, {kind}");
        }
        let integer = f.nonzero(&kinds);
        bad = val!(f, "or i1 {bad}, {integer}");
        let reads = self.footprints.values().any(|m| m.loads.is_some());
        let writes = self.footprints.values().any(|m| m.stores.is_some());
        let required = if reads { f.lay.checked_read1 } else { 0 } | if writes { 2 } else { 0 };
        let mask = f.get("i32", "mem_mask");
        let bits = val!(f, "and i32 {mask}, {required}");
        let unavailable = val!(f, "icmp ne i32 {bits}, {required}");
        bad = val!(f, "or i1 {bad}, {unavailable}");
        if writes {
            let dirty = f.mload("i64", f.lay.dsp_dirty);
            let tracked = val!(f, "icmp ne i64 {dirty}, 0");
            bad = val!(f, "or i1 {bad}, {tracked}");
        }

        let mut roots = BTreeMap::new();
        let mut offsets = BTreeMap::new();
        for (&root, footprint) in &self.footprints {
            let Some(span) = &footprint.span else {
                continue;
            };
            let input = entry_gpr(f, &mut roots, root);
            let address = add(f, &input, span.start);
            let low = val!(f, "and i32 {address}, 3");
            let unaligned = f.nonzero(&low);
            let folded = val!(f, "and i32 {address}, {}", c32(0xbfff_ffff));
            let first = val!(f, "sub i32 {folded}, {}", c32(0x8000_0000));
            let len = span.end - span.start;
            let outside = val!(f, "icmp ugt i32 {first}, {}", 0x0180_0000 - len);
            bad = val!(f, "or i1 {bad}, {unaligned}");
            bad = val!(f, "or i1 {bad}, {outside}");
            offsets.insert(root, (first, span.start));
        }
        check(f, &bad, fallback);
        let mut bad = "false".to_owned();
        for (&root, footprint) in &self.footprints {
            let Some((first, start)) = offsets.get(&root) else {
                continue;
            };
            if let Some(loads) = &footprint.loads {
                let low = add(f, first, loads.start - start);
                let high = add(f, first, loads.end - 1 - start);
                let pending_low = f.pending_copy(&low, &Bank::Fixed(false));
                let pending_high = f.pending_copy(&high, &Bank::Fixed(false));
                let pending = val!(f, "or i1 {pending_low}, {pending_high}");
                bad = val!(f, "or i1 {bad}, {pending}");
            }
            if let Some(stores) = &footprint.stores {
                let low = add(f, first, stores.start - start);
                let high = add(f, first, stores.end - 1 - start);
                let watched = watched(f, &low, &high);
                bad = val!(f, "or i1 {bad}, {watched}");
            }
        }
        let mut lanes: [[Option<Lane>; 2]; 32] = Default::default();
        check(f, &bad, fallback);

        // Snapshot every symbolic root before any instruction overwrites a local.
        for &step in &self.steps {
            if let Step::Gpr(_, ea) = step {
                entry_gpr(f, &mut roots, ea.root);
            }
        }
        let mut dirty = [0u8; 32];
        for &step in &self.steps {
            match step {
                Step::Gpr(dst, ea) => {
                    let root = entry_gpr(f, &mut roots, ea.root);
                    let value = add(f, &root, ea.displacement);
                    f.write(Reg::Gpr(dst), &value);
                }
                Step::Float(op) => {
                    let changed = emit_float(f, &mut lanes, op);
                    dirty[usize::from(op.dst)] |= changed;
                }
                Step::Memory(op, ea) => {
                    let (first, start) = &offsets[&ea.root];
                    let offset = add(f, first, ea.displacement - start);
                    let pointer = f.guest_pointer("%mem1", &offset);
                    emit_memory(f, &mut lanes, op, &pointer);
                    if !op.store {
                        let mask = if op.kind == TransferKind::Float(8) {
                            1
                        } else {
                            3
                        };
                        dirty[usize::from(op.register)] |= mask;
                    }
                    if op.update {
                        let root = entry_gpr(f, &mut roots, ea.root);
                        let value = add(f, &root, ea.displacement);
                        f.write(
                            Reg::Gpr(
                                op.address
                                    .base
                                    .expect("update addressing requires a base register"),
                            ),
                            &value,
                        );
                    }
                }
            }
        }
        for (r, [a, b]) in lanes.into_iter().enumerate() {
            let [a, b] = [(1, a), (2, b)].map(|(mask, lane)| lane.filter(|_| dirty[r] & mask != 0));
            if let (Some(Lane::Single(a)), Some(Lane::Single(b))) = (&a, &b) {
                let pair = vector(f, "i32", a, b);
                f.set_single_pair(r as u8, &pair);
            } else {
                for (i, lane) in [a, b].into_iter().enumerate() {
                    if let Some(lane) = lane {
                        let value = lane.widen(f);
                        f.set_fpr(r as u8, i as u32, &value);
                    }
                }
            }
        }
        f.add_fast_float_count(&fpscr, self.arithmetic);
        if self.exact != 0 {
            let at = alchemii_runtime::region_abi::exact_float_operation_count_offset();
            f.add_float_stat(at, self.exact);
        }
    }
}

fn check(f: &mut Func<'_>, bad: &str, fallback: &str) {
    let next = f.label("paired_check");
    f.br_if(bad, fallback, &next, UNLIKELY);
    f.at(&next);
}

fn add(f: &mut Func<'_>, base: &str, displacement: i32) -> String {
    val!(f, "add i32 {base}, {displacement}")
}

fn entry_gpr(f: &mut Func<'_>, roots: &mut BTreeMap<u8, String>, root: Option<u8>) -> String {
    root.map_or_else(
        || "0".to_owned(),
        |r| {
            roots
                .entry(r)
                .or_insert_with(|| f.read(Reg::Gpr(r)))
                .clone()
        },
    )
}

pub(super) fn watched(f: &mut Func<'_>, low: &str, high: &str) -> String {
    let map = f.mbuffer(f.lay.watched1);
    let byte = |f: &mut Func<'_>, address: &str| {
        // The watched map has one bit per 32-byte block, least significant first.
        let index = val!(f, "lshr i32 {address}, 8");
        let ptr = f.guest_pointer(&map, &index);
        let bits = val!(f, "load i8, ptr {ptr}, {TBAA_MACHINE}");
        let bits = val!(f, "zext i8 {bits} to i32");
        let block = val!(f, "lshr i32 {address}, 5");
        let bit = val!(f, "and i32 {block}, 7");
        (index, bits, bit)
    };
    let (first, lower, low_bit) = byte(f, low);
    let (last, upper, high_bit) = byte(f, high);
    let low_mask = val!(f, "shl i32 -1, {low_bit}");
    let shift = val!(f, "xor i32 {high_bit}, 7");
    let high_mask = val!(f, "lshr i32 255, {shift}");
    let left = val!(f, "and i32 {lower}, {low_mask}");
    let right = val!(f, "and i32 {upper}, {high_mask}");
    let same = val!(f, "icmp eq i32 {first}, {last}");
    let both = val!(f, "or i32 {left}, {right}");
    let overlap = val!(f, "and i32 {left}, {high_mask}");
    let bits = val!(f, "select i1 {same}, i32 {overlap}, i32 {both}");
    f.nonzero(&bits)
}

#[derive(Clone)]
enum Lane {
    Single(String),
    Wide(String),
}

impl Lane {
    fn widen(self, f: &mut Func<'_>) -> String {
        match self {
            Self::Single(bits) => val!(f, "call i64 @widen_single(i32 {bits})"),
            Self::Wide(bits) => bits,
        }
    }

    fn single(self) -> String {
        match self {
            Self::Single(bits) => bits,
            Self::Wide(_) => unreachable!("the batch requires a known single operand"),
        }
    }
}

type Lanes = [[Option<Lane>; 2]; 32];

fn lane(f: &mut Func<'_>, lanes: &Lanes, r: u8, i: u32) -> Lane {
    lanes[r as usize][i as usize]
        .clone()
        .unwrap_or_else(|| Lane::Wide(f.fpr(r, i)))
}

fn vector(f: &mut Func<'_>, ty: &str, a: &str, b: &str) -> String {
    let first = val!(f, "insertelement <2 x {ty}> poison, {ty} {a}, i32 0");
    val!(f, "insertelement <2 x {ty}> {first}, {ty} {b}, i32 1")
}

fn emit_float(f: &mut Func<'_>, lanes: &mut Lanes, op: Float) -> u8 {
    let pair = op.precision == Precision::Pair;
    let use_vector = pair && !matches!(op.op, FloatOp::Sum(_));
    let (ty, fma) = if use_vector {
        ("<2 x float>", "v2f32")
    } else {
        ("float", "f32")
    };
    let operand = |f: &mut Func<'_>, (r, i): (u8, Option<u32>)| {
        let a = lane(f, lanes, r, i.unwrap_or(0)).single();
        if use_vector {
            let b = i.map_or_else(|| lane(f, lanes, r, 1).single(), |_| a.clone());
            let v = vector(f, "i32", &a, &b);
            val!(f, "bitcast <2 x i32> {v} to {ty}")
        } else {
            val!(f, "bitcast i32 {a} to {ty}")
        }
    };
    let result = match op.op {
        FloatOp::Move | FloatOp::Abs | FloatOp::Neg | FloatOp::Nabs => {
            let mut bits = |i| {
                let apply = |f: &mut Func<'_>, bits: String, width| {
                    let sign = if width == 32 {
                        i32::MIN as i64
                    } else {
                        i64::MIN
                    };
                    match op.op {
                        FloatOp::Abs => val!(f, "and i{width} {bits}, {}", !sign),
                        FloatOp::Neg => val!(f, "xor i{width} {bits}, {sign}"),
                        FloatOp::Nabs => val!(f, "or i{width} {bits}, {sign}"),
                        _ => bits,
                    }
                };
                match lane(f, lanes, op.b, i) {
                    Lane::Single(bits) => Lane::Single(apply(f, bits, 32)),
                    Lane::Wide(bits) => Lane::Wide(apply(f, bits, 64)),
                }
            };
            [Some(bits(0)), pair.then(|| bits(1))]
        }
        FloatOp::Merge(a, b) => [
            Some(lane(f, lanes, op.a, u32::from(a))),
            Some(lane(f, lanes, op.b, u32::from(b))),
        ],
        _ => {
            let result = match arithmetic(op).expect("the batch only uses supported operations") {
                Arithmetic::Binary(instruction, a, b) => {
                    let a = operand(f, a);
                    let b = operand(f, b);
                    val!(f, "{instruction} {ty} {a}, {b}")
                }
                Arithmetic::Product {
                    left,
                    right,
                    addend,
                } => {
                    let a = operand(f, (left, None));
                    let c = operand(f, right);
                    if let Some((b, subtract)) = addend {
                        let b = operand(f, (b, None));
                        let b = if subtract {
                            val!(f, "fneg {ty} {b}")
                        } else {
                            b
                        };
                        val!(f, "call {ty} @llvm.fma.{fma}({ty} {a}, {ty} {c}, {ty} {b})")
                    } else {
                        val!(f, "fmul {ty} {a}, {c}")
                    }
                }
            };
            if use_vector {
                let bits = val!(f, "bitcast {ty} {result} to <2 x i32>");
                unpack(f, &bits).map(|bits| Some(Lane::Single(bits)))
            } else {
                let bits = val!(f, "bitcast {ty} {result} to i32");
                if let FloatOp::Sum(i) = op.op {
                    let other = lane(f, lanes, op.c, u32::from(1 - i));
                    let mut both = [Some(other), Some(Lane::Single(bits))];
                    if i == 0 {
                        both.swap(0, 1);
                    }
                    both
                } else {
                    [Some(Lane::Single(bits.clone())), Some(Lane::Single(bits))]
                }
            }
        }
    };
    let mut changed = 0;
    for (i, value) in result.into_iter().enumerate() {
        if value.is_some() {
            lanes[op.dst as usize][i] = value;
            changed |= 1 << i;
        }
    }
    changed
}

fn unpack(f: &mut Func<'_>, lanes: &str) -> [String; 2] {
    [
        val!(f, "extractelement <2 x i32> {lanes}, i32 0"),
        val!(f, "extractelement <2 x i32> {lanes}, i32 1"),
    ]
}

fn emit_memory(f: &mut Func<'_>, lanes: &mut Lanes, op: Transfer, ptr: &str) {
    let r = op.register;
    let set = &mut lanes[r as usize];
    match (op.kind, op.store) {
        (TransferKind::Quantized { single: false, .. }, false) => {
            let bits = f.load_single_pair(ptr, 1);
            *set = unpack(f, &bits).map(|bits| Some(Lane::Single(bits)));
        }
        (TransferKind::Quantized { single: true, .. } | TransferKind::Float(4), false) => {
            let be = val!(f, "load i32, ptr {ptr}, align 4, {TBAA_GUEST}");
            let bits = f.swap(4, &be);
            let other = if op.kind == TransferKind::Float(4) {
                bits.clone()
            } else {
                "1065353216".into()
            };
            *set = [Some(Lane::Single(bits)), Some(Lane::Single(other))];
        }
        (TransferKind::Float(8), false) => {
            let be = val!(f, "load i64, ptr {ptr}, align 4, {TBAA_GUEST}");
            set[0] = Some(Lane::Wide(f.swap(8, &be)));
        }
        (TransferKind::Quantized { single, .. }, true) => {
            let encode = |f: &mut Func<'_>, i| match lane(f, lanes, r, i) {
                Lane::Single(bits) => bits,
                Lane::Wide(bits) => val!(f, "call i32 @quantized_single(i64 {bits})"),
            };
            let a = encode(f, 0);
            if single {
                let be = f.swap(4, &a);
                ins!(f, "store i32 {be}, ptr {ptr}, align 4, {TBAA_GUEST}");
            } else {
                let b = encode(f, 1);
                let bits = vector(f, "i32", &a, &b);
                let be = val!(f, "call <2 x i32> @llvm.bswap.v2i32(<2 x i32> {bits})");
                ins!(f, "store <2 x i32> {be}, ptr {ptr}, align 4, {TBAA_GUEST}");
            }
        }
        (TransferKind::Float(8), true) => {
            let bits = lane(f, lanes, r, 0).widen(f);
            let be = f.swap(8, &bits);
            ins!(f, "store i64 {be}, ptr {ptr}, align 4, {TBAA_GUEST}");
        }
        (TransferKind::Unsigned(4), true) => {
            let bits = f.read(Reg::Gpr(r));
            let be = f.swap(4, &bits);
            ins!(f, "store i32 {be}, ptr {ptr}, align 4, {TBAA_GUEST}");
        }
        _ => unreachable!("the batch only uses supported transfers"),
    }
}
