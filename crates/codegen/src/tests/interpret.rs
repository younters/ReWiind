//! Runs `ir::Func`s directly. Slow and plain: the reference for what they mean.

use super::{Memory, outside, plain, programs};
use crate::ir::*;
use std::collections::HashMap;

pub enum Outcome {
    Done(u64),
    TooLong,
    Wrong(String),
}

enum Stop {
    TooLong,
    Wrong(String),
}

pub struct Interpreter<'m> {
    module: &'m Module,
    functions: HashMap<Sym, Func>,
    /// The tables, in memory of their own.
    data: HashMap<Sym, Vec<u64>>,
    left: u32,
}

/// Marks the address of a function, which is never read through.
const FUNCTION: u64 = 0x5a << 56;

fn lanes(ty: Ty) -> usize {
    1 + usize::from(ty.is_vector())
}

/// Applies `f` to each lane.
fn each(ty: Ty, args: &[u128], from: Ty, f: impl Fn(&[u64]) -> u64) -> u128 {
    let mut out = 0;
    for lane in 0..lanes(ty) {
        let (from, to) = (from.lane(), ty.lane());
        let args: Vec<u64> = args
            .iter()
            .map(|a| (a >> (lane as u32 * from.bits())) as u64 & from_mask(from))
            .collect();
        out |= u128::from(f(&args) & from_mask(to)) << (lane as u32 * to.bits());
    }
    out
}

fn from_mask(ty: Ty) -> u64 {
    if ty.bits() >= 64 {
        u64::MAX
    } else {
        (1 << ty.bits()) - 1
    }
}

fn signed(ty: Ty, a: u64) -> i64 {
    let shift = 64 - ty.bits();
    ((a << shift) as i64) >> shift
}

fn float(
    ty: Ty,
    args: &[u64],
    single: impl Fn(&[f32]) -> f32,
    double: impl Fn(&[f64]) -> f64,
) -> u64 {
    if ty == Ty::F32 {
        let args: Vec<f32> = args.iter().map(|&a| f32::from_bits(a as u32)).collect();
        u64::from(single(&args).to_bits())
    } else {
        let args: Vec<f64> = args.iter().map(|&a| f64::from_bits(a)).collect();
        double(&args).to_bits()
    }
}

/// A computation, given its operands and their type.
fn compute(op: Op, ty: Ty, from: Ty, args: &[u128], imm: i64) -> Option<u128> {
    let lane = from.lane();
    let bits = lane.bits();
    let ints = |f: &dyn Fn(u64, u64) -> u64| Some(each(ty, args, from, |a| f(a[0], a[1])));
    let floats = |single: &dyn Fn(&[f32]) -> f32, double: &dyn Fn(&[f64]) -> f64| {
        Some(each(ty, args, from, |a| float(lane, a, single, double)))
    };
    let part = |v: u128, n: i64| (v >> (n as u32 * bits)) as u64 & from_mask(lane);
    let pack = |a: u64, b: u64| u128::from(a) | u128::from(b) << ty.lane().bits();
    let yes = |b: bool| if ty.is_vector() { u64::MAX } else { u64::from(b) } * u64::from(b);
    match op {
        Op::Add => ints(&|a, b| a.wrapping_add(b)),
        Op::Sub => ints(&|a, b| a.wrapping_sub(b)),
        Op::Mul => ints(&|a, b| a.wrapping_mul(b)),
        Op::Udiv => ints(&|a, b| a.checked_div(b).unwrap_or(0)),
        Op::Sdiv => ints(&|a, b| match signed(lane, b) {
            0 => 0,
            b => signed(lane, a).wrapping_div(b) as u64,
        }),
        Op::And => ints(&|a, b| a & b),
        Op::Or => ints(&|a, b| a | b),
        Op::Xor => ints(&|a, b| a ^ b),
        // Amounts count modulo the width: the passes may drop a mask that does just that.
        Op::Shl => ints(&|a, b| a << (b as u32 % bits)),
        Op::Lshr => ints(&|a, b| a >> (b as u32 % bits)),
        Op::Ashr => ints(&|a, b| (signed(lane, a) >> (b as u32 % bits)) as u64),
        Op::Rotl => ints(&|a, b| match b as u32 % bits {
            0 => a,
            n => a << n | a >> (bits - n),
        }),
        Op::Fshr => Some(u128::from(
            ((args[0] << 64 | args[1]) >> (args[2] as u32 % 64)) as u64,
        )),
        Op::Umin => ints(&|a, b| a.min(b)),
        Op::Umax => ints(&|a, b| a.max(b)),
        Op::Smin => ints(&|a, b| signed(lane, a).min(signed(lane, b)) as u64),
        Op::Smax => ints(&|a, b| signed(lane, a).max(signed(lane, b)) as u64),
        Op::Clz => Some(each(ty, args, from, |a| {
            u64::from(a[0].leading_zeros() - (64 - bits))
        })),
        Op::Ctz => Some(each(ty, args, from, |a| {
            u64::from(a[0].trailing_zeros().min(bits))
        })),
        Op::Bswap => Some(each(ty, args, from, |a| a[0].swap_bytes() >> (64 - bits))),
        Op::Zext | Op::Trunc => Some(each(ty, args, from, |a| a[0])),
        Op::Sext => Some(each(ty, args, from, |a| signed(lane, a[0]) as u64)),
        Op::Bitcast => Some(args[0]),
        Op::Fadd => floats(&|a| a[0] + a[1], &|a| a[0] + a[1]),
        Op::Fsub => floats(&|a| a[0] - a[1], &|a| a[0] - a[1]),
        Op::Fmul => floats(&|a| a[0] * a[1], &|a| a[0] * a[1]),
        Op::Fdiv => floats(&|a| a[0] / a[1], &|a| a[0] / a[1]),
        Op::Fneg => floats(&|a| -a[0], &|a| -a[0]),
        Op::Fabs => floats(&|a| a[0].abs(), &|a| a[0].abs()),
        Op::Fma => floats(&|a| a[0].mul_add(a[1], a[2]), &|a| a[0].mul_add(a[1], a[2])),
        Op::Fpext => Some(each(ty, args, from, |a| {
            f64::from(f32::from_bits(a[0] as u32)).to_bits()
        })),
        Op::Fptrunc => Some(each(ty, args, from, |a| {
            u64::from((f64::from_bits(a[0]) as f32).to_bits())
        })),
        Op::Sitofp => Some(each(ty, args, from, |a| {
            let n = signed(lane, a[0]);
            if ty.lane() == Ty::F32 {
                u64::from((n as f32).to_bits())
            } else {
                (n as f64).to_bits()
            }
        })),
        Op::FptosiSat => Some(each(ty, args, from, |a| {
            let x = if lane == Ty::F32 {
                f64::from(f32::from_bits(a[0] as u32))
            } else {
                f64::from_bits(a[0])
            };
            if ty.lane() == Ty::I32 {
                x as i32 as u64
            } else {
                x as i64 as u64
            }
        })),
        Op::Icmp(cc) => Some(each(ty, args, from, |a| yes(cc.eval(a[0], a[1], lane)))),
        Op::Fcmp(fcc) => Some(each(ty, args, from, |a| {
            let x: Vec<f64> = a
                .iter()
                .map(|&a| match lane {
                    Ty::F32 => f64::from(f32::from_bits(a as u32)),
                    _ => f64::from_bits(a),
                })
                .collect();
            let is = match x[0].partial_cmp(&x[1]) {
                Some(std::cmp::Ordering::Less) => Fcc::LT,
                Some(std::cmp::Ordering::Equal) => Fcc::EQ,
                Some(std::cmp::Ordering::Greater) => Fcc::GT,
                None => Fcc::UN,
            };
            yes(fcc.0 & is != 0)
        })),
        Op::Lane => Some(u128::from(part(args[0], imm))),
        Op::SetLane => {
            let other = part(args[0], 1 - imm);
            let new = args[1] as u64 & from_mask(lane);
            Some(if imm == 0 {
                pack(new, other)
            } else {
                pack(other, new)
            })
        }
        Op::Splat => Some(pack(args[0] as u64, args[0] as u64)),
        Op::Pack => Some(pack(args[0] as u64, args[1] as u64)),
        Op::Shuffle => Some(pack(part(args[0], imm & 1), part(args[1], imm >> 1 & 1))),
        Op::AllOf => Some(u128::from(part(args[0], 0) != 0 && part(args[0], 1) != 0)),
        Op::AnyOf => Some(u128::from(part(args[0], 0) != 0 || part(args[0], 1) != 0)),
        Op::Part => Some(if imm == 0 {
            args[0] & u128::from(u64::MAX)
        } else {
            args[0] >> 64 & 0xffff_ffff
        }),
        Op::MkPair => Some(args[0] | (args[1] & 0xffff_ffff) << 64),
        _ => None,
    }
}

impl<'m> Interpreter<'m> {
    pub fn new(module: &'m Module, functions: Vec<Func>) -> Self {
        let mut data: HashMap<Sym, Vec<u64>> = HashMap::new();
        for table in &module.data {
            let mut bytes = Vec::new();
            for item in &table.items {
                match *item {
                    Datum::I8(n) => bytes.push(n),
                    Datum::I32(n) => bytes.extend(n.to_ne_bytes()),
                    Datum::I64(n) => bytes.extend(n.to_ne_bytes()),
                    Datum::Ptr(p) => {
                        let p = p.map_or(0, |p| FUNCTION | u64::from(p));
                        bytes.extend(p.to_ne_bytes());
                    }
                }
            }
            bytes.resize(bytes.len().next_multiple_of(8), 0);
            let words = bytes.chunks(8).map(|b| {
                let b: [u8; 8] = b.try_into().expect("eight bytes");
                u64::from_ne_bytes(b)
            });
            data.insert(table.sym, words.collect());
        }
        Interpreter {
            module,
            functions: functions.into_iter().map(|f| (f.sym, f)).collect(),
            data,
            left: 0,
        }
    }

    pub fn run(&mut self, name: &str, args: &[u64], memory: &mut Memory) -> Outcome {
        self.left = 60_000;
        let mut all = vec![memory.state.as_mut_ptr() as u128];
        all.extend(args.iter().map(|&a| u128::from(a)));
        match self.call(self.module.names[name], all, memory) {
            Ok(v) => Outcome::Done(v as u64),
            Err(Stop::TooLong) => Outcome::TooLong,
            Err(Stop::Wrong(e)) => Outcome::Wrong(e),
        }
    }

    fn call(&mut self, sym: Sym, args: Vec<u128>, memory: &mut Memory) -> Result<u128, Stop> {
        if let Some(f) = self.functions.remove(&sym) {
            // No program calls a function that is still running.
            let result = self.function(&f, args, memory);
            self.functions.insert(sym, f);
            return result;
        }
        let name = &self.module.symbols[sym as usize].name;
        let id = programs::OUTSIDE.iter().position(|o| o.name == name);
        let Some(id) = id else {
            return Err(Stop::Wrong(format!("call to {name}")));
        };
        let (mut ints, mut doubles) = ([0; 8], [0.0; 8]);
        let (mut int, mut double) = (0, 0);
        for (arg, ty) in args
            .iter()
            .zip(["ptr"].iter().chain(programs::OUTSIDE[id].args))
        {
            if *ty == "double" {
                doubles[double] = f64::from_bits(*arg as u64);
                double += 1;
            } else {
                ints[int] = *arg as u64;
                int += 1;
            }
        }
        let back = outside(memory, id, &ints, &doubles);
        Ok(match programs::OUTSIDE[id].ret {
            "double" => u128::from(back.double.to_bits()),
            "{ ptr, i32 }" => {
                u128::from(back.ints[0]) | u128::from(back.ints[1] & 0xffff_ffff) << 64
            }
            _ => u128::from(back.ints[0]),
        })
    }

    fn function(&mut self, f: &Func, args: Vec<u128>, memory: &mut Memory) -> Result<u128, Stop> {
        let mut slots: Vec<Vec<u128>> = f
            .slots
            .iter()
            .map(|&n| vec![0; n.div_ceil(16) as usize])
            .collect();
        let slots: Vec<u64> = slots.iter_mut().map(|s| s.as_mut_ptr() as u64).collect();
        let mut values: Vec<Option<u128>> = vec![None; f.insts.len()];
        let mut block = 0;
        let mut incoming = args;
        loop {
            let b = &f.blocks[block as usize];
            for (&p, v) in b.params.iter().zip(&incoming) {
                values[p as usize] = Some(v & wide_mask(f.ty(p)));
            }
            for &v in &b.insts {
                self.left = self.left.checked_sub(1).ok_or(Stop::TooLong)?;
                let value = self.inst(f, v, &values, &slots, memory)?;
                values[v as usize] = Some(value & wide_mask(f.ty(v)));
            }
            self.left = self.left.checked_sub(1).ok_or(Stop::TooLong)?;
            let get = |v: V| self.value(f, v, &values, &slots);
            let edge = match &b.term {
                Term::Jump(e) => e,
                Term::If(c, yes, no, _) => {
                    if get(*c)? & 1 != 0 {
                        yes
                    } else {
                        no
                    }
                }
                Term::Switch(v, default, cases) => {
                    let v = get(*v)? as u64;
                    cases.iter().find(|c| c.0 == v).map_or(default, |c| &c.1)
                }
                Term::Ret(NONE) => return Ok(0),
                Term::Ret(v) => return get(*v),
                Term::Tail(call) => {
                    let (sym, args) = self.target(f, *call, &values, &slots)?;
                    return self.call(sym, args, memory);
                }
                Term::Unreachable => return Err(Stop::Wrong("reached the unreachable".into())),
            };
            let args: Result<Vec<u128>, Stop> = edge.args.iter().map(|&v| get(v)).collect();
            incoming = args?;
            block = edge.to;
        }
    }

    fn target(
        &self,
        f: &Func,
        call: u32,
        values: &[Option<u128>],
        slots: &[u64],
    ) -> Result<(Sym, Vec<u128>), Stop> {
        let info = &f.calls[call as usize];
        let sym = match info.callee {
            Callee::Sym(s) => s,
            Callee::Value(v) => (self.value(f, v, values, slots)? as u64 ^ FUNCTION) as Sym,
        };
        let args = info.args.iter().map(|&v| self.value(f, v, values, slots));
        Ok((sym, args.collect::<Result<_, _>>()?))
    }

    /// A value made earlier. Constants and addresses need no place in a block.
    fn value(&self, f: &Func, v: V, values: &[Option<u128>], slots: &[u64]) -> Result<u128, Stop> {
        let inst = f.at(v);
        match inst.op {
            Op::Const => {
                let bits = u128::from(inst.imm as u64) | u128::from(f.high_bits(v)) << 64;
                Ok(bits & wide_mask(inst.ty))
            }
            Op::Undef => Ok(0),
            Op::SymAddr => {
                let sym = inst.imm as Sym;
                let address = self.data.get(&sym).map(|d| d.as_ptr() as u64);
                Ok(address.unwrap_or(FUNCTION | u64::from(sym)).into())
            }
            Op::SlotAddr => Ok(slots[inst.imm as usize].into()),
            _ => values[v as usize]
                .ok_or_else(|| Stop::Wrong(format!("value {v} ({inst:?}) read before it is made"))),
        }
    }

    fn inst(
        &mut self,
        f: &Func,
        v: V,
        values: &[Option<u128>],
        slots: &[u64],
        memory: &mut Memory,
    ) -> Result<u128, Stop> {
        let inst = f.at(v);
        if inst.op == Op::Call {
            let (sym, args) = self.target(f, inst.imm as u32, values, slots)?;
            return self.call(sym, args, memory);
        }
        let args = inst.args().iter().map(|&a| self.value(f, a, values, slots));
        let args = args.collect::<Result<Vec<u128>, _>>()?;
        match inst.op {
            Op::Load => {
                let at = (args[0] as u64).wrapping_add(inst.imm as u64) as *const u8;
                let mut bytes = [0; 16];
                // SAFETY: the programs only reach their state, guest memory, slots and tables,
                // which are alive, and bytes of the state and guest memory are reached only
                // through addresses.
                unsafe {
                    at.copy_to_nonoverlapping(bytes.as_mut_ptr(), inst.ty.bytes() as usize);
                }
                Ok(u128::from_le_bytes(bytes))
            }
            Op::Store => {
                let at = (args[0] as u64).wrapping_add(inst.imm as u64) as *mut u8;
                let bytes = args[1].to_le_bytes();
                // SAFETY: as for loads; no program writes to a table.
                unsafe {
                    at.copy_from_nonoverlapping(
                        bytes.as_ptr(),
                        f.ty(inst.args[1]).bytes() as usize,
                    );
                }
                Ok(0)
            }
            Op::Select => {
                let from = f.ty(inst.args[0]);
                Ok(if from == Ty::I1 {
                    args[if args[0] & 1 != 0 { 1 } else { 2 }]
                } else {
                    args[0] & args[1] | !args[0] & args[2]
                })
            }
            Op::Const | Op::Undef | Op::SymAddr | Op::SlotAddr => self.value(f, v, values, slots),
            op => {
                let from = inst.args().first().map_or(inst.ty, |&a| f.ty(a));
                compute(op, inst.ty, from, &args, inst.imm)
                    .ok_or_else(|| Stop::Wrong(format!("{op:?} is not known")))
            }
        }
    }
}

fn wide_mask(ty: Ty) -> u128 {
    match ty.bits() {
        128 => u128::MAX,
        bits => (1 << bits) - 1,
    }
}

#[test]
fn nan_bits_are_plain() {
    assert_eq!(
        plain(-f64::NAN),
        plain(f64::from_bits(0x7ff0_0000_0000_0001))
    );
}
