//! The routine that many titles' Remote library offers to place a cursor (spec 03c §1, "Cursor
//! gain"), known by what it computes: with a position `p`, a rectangle of height `h` and a
//! ratio `r` it stores `(a·h·r·p.x, b·h·p.y)` and does nothing else.
//!
//! Its instructions run on symbols instead of numbers. A sum of products describes each result,
//! so neither the order of the products nor the registers matter.

use super::{Instruction, returns};
use crate::{Machine, ppc};
use ppc::{Alu, Float, FloatOp, Op, Precision, Transfer, TransferKind, Value};
use std::collections::BTreeMap;

/// `1.2 · ½ · 0.908` and `1.2 · ½`: what remains beside the height, the ratio and the position.
const SCALE: [f64; 2] = [0.5448, 0.6];
const MAX_INSTRUCTIONS: usize = 128;
const MAX_TERMS: usize = 4;
const MAX_FACTORS: usize = 10;

/// A value the routine is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Symbol {
    /// A float at an offset from what a general register held at entry.
    Memory { base: u8, offset: i32, double: bool },
    /// A float at an address the instructions name.
    Fixed { address: u32, double: bool },
    /// A floating-point register at entry.
    Register(u8),
}

impl Symbol {
    /// The title's own data: the registers that hold its two small data areas, or a named address.
    fn constant(self) -> bool {
        matches!(self, Self::Fixed { .. } | Self::Memory { base: 2 | 13, .. })
    }

    fn read(self, m: &Machine) -> Option<f64> {
        let load = |address, double| {
            if double {
                m.compiled_ram_load::<8>(address).map(f64::from_bits)
            } else {
                m.compiled_ram_load::<4>(address)
                    .map(|bits| f64::from(f32::from_bits(bits as u32)))
            }
        };
        match self {
            Self::Memory {
                base,
                offset,
                double,
            } => load(
                m.cpu.gpr[usize::from(base)].wrapping_add_signed(offset),
                double,
            ),
            Self::Fixed { address, double } => load(address, double),
            Self::Register(register) => Some(f64::from_bits(m.cpu.fpr[usize::from(register)][0])),
        }
    }
}

/// A product: a number times symbols, each with how often it divides.
#[derive(Clone, Debug, PartialEq)]
struct Term {
    number: f64,
    /// Sorted. True divides.
    factors: Vec<(Symbol, bool)>,
}

/// A sum of products; no term is 0.
#[derive(Clone, Debug, Default, PartialEq)]
struct Sum(Vec<Term>);

impl Sum {
    fn symbol(symbol: Symbol) -> Self {
        Self(vec![Term {
            number: 1.,
            factors: vec![(symbol, false)],
        }])
    }

    fn negated(mut self) -> Self {
        for term in &mut self.0 {
            term.number = -term.number;
        }
        self
    }

    fn plus(mut self, other: Self) -> Option<Self> {
        for term in other.0 {
            match self
                .0
                .iter()
                .position(|known| known.factors == term.factors)
            {
                Some(at) => {
                    self.0[at].number += term.number;
                    if self.0[at].number == 0. {
                        self.0.remove(at);
                    }
                }
                None => self.0.push(term),
            }
        }
        (self.0.len() <= MAX_TERMS).then_some(self)
    }

    fn times(&self, other: &Self) -> Option<Self> {
        let mut sum = Self::default();
        for a in &self.0 {
            for b in &other.0 {
                let mut factors = a.factors.clone();
                factors.extend(&b.factors);
                factors.sort_unstable();
                if factors.len() > MAX_FACTORS {
                    return None;
                }
                sum = sum.plus(Self(vec![Term {
                    number: a.number * b.number,
                    factors,
                }]))?;
            }
        }
        Some(sum)
    }

    /// Division by one product.
    fn over(&self, other: &Self) -> Option<Self> {
        let [by] = other.0.as_slice() else {
            return None;
        };
        let mut factors: Vec<_> = by.factors.iter().map(|&(s, below)| (s, !below)).collect();
        factors.sort_unstable();
        self.times(&Self(vec![Term {
            number: by.number.recip(),
            factors,
        }]))
    }
}

/// What a general register or a word on the stack holds.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Word {
    Entry {
        base: u8,
        offset: i32,
    },
    Number(u32),
    /// A float's bits on their way from one place to another.
    Copy(Symbol),
    Unknown,
}

type Lanes = [Option<Sum>; 2];

/// The routine's operands, as places to look at when it is entered.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Cursor {
    position: [Symbol; 2],
    ratio: Symbol,
    /// The rectangle's left, top, right and bottom.
    rectangle: [Symbol; 4],
    /// The numbers and the title's constants in x and y.
    scale: [Term; 2],
}

/// One call's operands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CursorCall {
    pub position: [f32; 2],
    pub ratio: f32,
    pub size: [f32; 2],
}

struct Walk {
    words: [Word; 32],
    floats: Vec<Lanes>,
    /// The routine's own part of the stack, by offset from the stack pointer at entry.
    stack: BTreeMap<i32, Option<Sum>>,
    /// Stores elsewhere, by the register at entry and the offset.
    stored: BTreeMap<(u8, i32), Option<Sum>>,
}

impl Walk {
    fn new() -> Self {
        Self {
            words: std::array::from_fn(|base| Word::Entry {
                base: base as u8,
                offset: 0,
            }),
            floats: (0..32)
                .map(|register| [Some(Sum::symbol(Symbol::Register(register))), None])
                .collect(),
            stack: BTreeMap::new(),
            stored: BTreeMap::new(),
        }
    }

    fn value(&self, value: Value) -> Word {
        match value {
            Value::Reg(register) => self.words[usize::from(register)],
            Value::Imm(number) => Word::Number(number),
            Value::Carry => Word::Unknown,
        }
    }

    fn add(a: Word, b: Word) -> Word {
        match (a, b) {
            (Word::Number(a), Word::Number(b)) => Word::Number(a.wrapping_add(b)),
            (Word::Entry { base, offset }, Word::Number(n))
            | (Word::Number(n), Word::Entry { base, offset }) => Word::Entry {
                base,
                offset: offset.wrapping_add(n as i32),
            },
            _ => Word::Unknown,
        }
    }

    fn at(address: Word, further: i32, double: bool) -> Option<Symbol> {
        match address {
            Word::Entry { base, offset } => Some(Symbol::Memory {
                base,
                offset: offset.checked_add(further)?,
                double,
            }),
            Word::Number(address) => Some(Symbol::Fixed {
                address: address.wrapping_add_signed(further),
                double,
            }),
            _ => None,
        }
    }

    /// The float at `address`. `None` when it is not known, which only matters if it is used.
    fn load(&self, address: Word, further: i32, double: bool) -> Option<Sum> {
        if let Word::Entry { base: 1, offset } = address
            && let Some(own) = self.stack.get(&(offset + further))
        {
            return own.clone();
        }
        Self::at(address, further, double).map(Sum::symbol)
    }

    fn store(&mut self, address: Word, further: i32, sum: Option<Sum>) -> Option<()> {
        let Word::Entry { base, offset } = address else {
            return None;
        };
        let offset = offset.checked_add(further)?;
        if base == 1 && offset < 0 {
            self.stack.insert(offset, sum);
        } else {
            self.stored.insert((base, offset), sum);
        }
        Some(())
    }

    fn memory(&mut self, transfer: Transfer) -> Option<()> {
        let Transfer {
            kind,
            address,
            register,
            store,
            update,
        } = transfer;
        let base = address
            .base
            .map_or(Word::Number(0), |r| self.words[usize::from(r)]);
        let at = Self::add(base, self.value(address.offset));
        let index = usize::from(register);
        let single = |sum: &Sum| match sum.0.as_slice() {
            [
                Term {
                    number: 1.,
                    factors,
                },
            ] => match factors.as_slice() {
                [(symbol, false)] => Some(*symbol),
                _ => None,
            },
            _ => None,
        };
        match kind {
            TransferKind::Unsigned(4) if store => {
                let sum = match self.words[index] {
                    Word::Copy(symbol) => Some(Sum::symbol(symbol)),
                    _ => None,
                };
                self.store(at, 0, sum)?;
            }
            TransferKind::Unsigned(4) => {
                self.words[index] = self
                    .load(at, 0, false)
                    .as_ref()
                    .and_then(single)
                    .map_or(Word::Unknown, Word::Copy);
            }
            TransferKind::Float(size @ (4 | 8)) => {
                if store {
                    let sum = self.floats[index][0].clone();
                    self.store(at, 0, sum)?;
                } else {
                    let sum = self.load(at, 0, size == 8);
                    // A single fills both halves.
                    let second = (size == 4).then(|| sum.clone()).flatten();
                    self.floats[index] = [sum, second];
                }
            }
            // Graphics quantization register 0 is the system's for plain floats.
            TransferKind::Quantized { gqr: 0, single } => {
                if store {
                    let [first, second] = self.floats[index].clone();
                    self.store(at, 0, first)?;
                    if !single {
                        self.store(at, 4, second)?;
                    }
                } else {
                    let second = if single {
                        None
                    } else {
                        self.load(at, 4, false)
                    };
                    self.floats[index] = [self.load(at, 0, false), second];
                }
            }
            _ => return None,
        }
        if update {
            self.words[usize::from(address.base?)] = at;
        }
        Some(())
    }

    fn float(&mut self, float: Float) -> Option<()> {
        let Float {
            op,
            precision,
            dst,
            a,
            b,
            c,
            record,
        } = float;
        if record {
            return None;
        }
        let get = |register: u8, lane: usize| self.floats[usize::from(register)][lane].clone();
        let product = |x: Option<Sum>, y: Option<Sum>| x?.times(&y?);
        let lane = |n: usize| -> Option<Option<Sum>> {
            let (a, b, c) = (|| get(a, n), || get(b, n), || get(c, n));
            Some(match op {
                FloatOp::Move | FloatOp::Round => b(),
                FloatOp::Neg => b().map(Sum::negated),
                FloatOp::Add => a().zip(b()).and_then(|(a, b)| a.plus(b)),
                FloatOp::Sub => a().zip(b()).and_then(|(a, b)| a.plus(b.negated())),
                FloatOp::Mul => product(a(), c()),
                FloatOp::Div => a().zip(b()).and_then(|(a, b)| a.over(&b)),
                FloatOp::Madd | FloatOp::Nmadd => {
                    let sum = product(a(), c()).zip(b()).and_then(|(p, b)| p.plus(b));
                    if op == FloatOp::Madd {
                        sum
                    } else {
                        sum.map(Sum::negated)
                    }
                }
                FloatOp::Msub | FloatOp::Nmsub => {
                    let sum = product(a(), c())
                        .zip(b())
                        .and_then(|(p, b)| p.plus(b.negated()));
                    if op == FloatOp::Msub {
                        sum
                    } else {
                        sum.map(Sum::negated)
                    }
                }
                FloatOp::MulScalar(from) => product(a(), get(float.c, usize::from(from))),
                FloatOp::MaddScalar(from) => product(a(), get(float.c, usize::from(from)))
                    .zip(b())
                    .and_then(|(p, b)| p.plus(b)),
                FloatOp::Merge(first, second) => {
                    if n == 0 {
                        get(float.a, usize::from(first))
                    } else {
                        get(float.b, usize::from(second))
                    }
                }
                _ => return None,
            })
        };
        let first = lane(0)?;
        let second = match precision {
            Precision::Pair => lane(1)?,
            Precision::Single => first.clone(),
            Precision::Double => self.floats[usize::from(dst)][1].clone(),
        };
        self.floats[usize::from(dst)] = [first, second];
        Some(())
    }

    fn step(&mut self, op: &Op) -> Option<()> {
        match op {
            Op::Memory(transfer) => self.memory(*transfer),
            Op::Float(float) => self.float(*float),
            Op::Assign(assign) if !assign.record && !assign.overflow && !assign.carry_in => {
                let (a, b) = (self.value(assign.a), self.value(assign.b));
                self.words[usize::from(assign.dst)] = match assign.op {
                    Alu::Add => Self::add(a, b),
                    // `mr` and the low half of an address.
                    Alu::Or => match (a, b) {
                        _ if assign.a == assign.b => a,
                        (Word::Number(a), Word::Number(b)) => Word::Number(a | b),
                        (word, Word::Number(0)) | (Word::Number(0), word) => word,
                        _ => Word::Unknown,
                    },
                    _ => Word::Unknown,
                };
                Some(())
            }
            Op::Noop { .. } => Some(()),
            _ => None,
        }
    }
}

impl Walk {
    /// What the walk found, if it is the routine's two products.
    fn finish(self) -> Option<Cursor> {
        let mut stored = self.stored.into_iter();
        let ((base, offset), x) = stored.next()?;
        let ((other, next), y) = stored.next()?;
        if stored.next().is_some() || other != base || next != offset.checked_add(4)? {
            return None;
        }
        let [x, y] = [Product::of(&x?)?, Product::of(&y?)?];
        if x.height != y.height {
            return None;
        }
        let [across] = y.rest.as_slice() else {
            return None;
        };
        let Symbol::Memory {
            base,
            offset: down,
            double: false,
        } = *across
        else {
            return None;
        };
        let place = |base, offset| Symbol::Memory {
            base,
            offset,
            double: false,
        };
        let position = [place(base, down.checked_sub(4)?), *across];
        let [one, two] = x.rest.as_slice() else {
            return None;
        };
        let ratio = match (*one == position[0], *two == position[0]) {
            (true, false) => *two,
            (false, true) => *one,
            _ => return None,
        };
        let (base, top) = x.height;
        Some(Cursor {
            position,
            ratio,
            rectangle: [
                place(base, top.checked_sub(4)?),
                place(base, top),
                place(base, top.checked_add(4)?),
                place(base, top.checked_add(8)?),
            ],
            scale: [x.scale, y.scale],
        })
    }
}

/// A sum of two products that differ only in one factor each: the rectangle's top and bottom.
struct Product {
    /// Where the top is: the register at entry and the offset. The bottom is 8 further.
    height: (u8, i32),
    /// The other operands.
    rest: Vec<Symbol>,
    scale: Term,
}

impl Product {
    fn of(sum: &Sum) -> Option<Self> {
        let [a, b] = sum.0.as_slice() else {
            return None;
        };
        if a.number != -b.number {
            return None;
        }
        let alone = |of: &Term, other: &Term| {
            let mut own = of.factors.iter().filter(|f| !other.factors.contains(f));
            own.next().copied().filter(|_| own.next().is_none())
        };
        let (
            (
                Symbol::Memory {
                    base,
                    offset: first,
                    double: false,
                },
                false,
            ),
            (
                Symbol::Memory {
                    base: same,
                    offset: second,
                    double: false,
                },
                false,
            ),
        ) = (alone(a, b)?, alone(b, a)?)
        else {
            return None;
        };
        if a.factors.len() != b.factors.len() || base != same || first.abs_diff(second) != 8 {
            return None;
        }
        let common = a.factors.iter().filter(|f| b.factors.contains(f)).copied();
        let (constants, rest): (Vec<_>, Vec<_>) = common.partition(|(s, _)| s.constant());
        Some(Self {
            height: (base, first.min(second)),
            rest: rest
                .into_iter()
                .map(|(symbol, below)| (!below).then_some(symbol))
                .collect::<Option<_>>()?,
            scale: Term {
                number: a.number,
                factors: constants,
            },
        })
    }
}

impl Cursor {
    /// The routine at `pc`, if it is one.
    pub(super) fn recognise(
        pc: u32,
        mut instruction: impl FnMut(u32) -> Option<Instruction>,
    ) -> Option<Self> {
        let mut walk = Walk::new();
        let mut at = pc;
        for _ in 0..MAX_INSTRUCTIONS {
            let op = instruction(at)?.op;
            if let Op::Branch(branch) = op {
                if returns(branch) {
                    return walk.finish();
                }
                // Only forward, always.
                at = branch
                    .direct(at)
                    .filter(|&to| !branch.link && branch.options & 20 == 20 && to > at)?;
                continue;
            }
            walk.step(&op)?;
            at = at.checked_add(4)?;
        }
        None
    }

    /// The operands now, on entry. `None` when the title's constants are not the routine's.
    pub(super) fn call(&self, m: &Machine) -> Option<CursorCall> {
        for (term, wanted) in self.scale.iter().zip(SCALE) {
            let mut scale = term.number.abs();
            for &(symbol, below) in &term.factors {
                let value = symbol.read(m)?;
                scale *= if below { value.recip() } else { value };
            }
            if (scale / wanted - 1.).abs() > 1e-4 {
                return None;
            }
        }
        let [x, y] = [self.position[0].read(m)?, self.position[1].read(m)?];
        let ratio = self.ratio.read(m)?;
        let [left, top, right, bottom] = [
            self.rectangle[0].read(m)?,
            self.rectangle[1].read(m)?,
            self.rectangle[2].read(m)?,
            self.rectangle[3].read(m)?,
        ];
        Some(CursorCall {
            position: [x as f32, y as f32],
            ratio: ratio as f32,
            size: [(right - left).abs() as f32, (bottom - top).abs() as f32],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lists the routine's places in the program at `ALCHEMII_CURSOR_PROGRAM`.
    #[test]
    #[ignore = "needs a program of the user's own"]
    fn find_in_a_program() {
        let bytes = std::fs::read(std::env::var("ALCHEMII_CURSOR_PROGRAM").unwrap()).unwrap();
        for start in 0..4 {
            let words: Vec<u32> = bytes[start..]
                .as_chunks()
                .0
                .iter()
                .map(|&word| u32::from_be_bytes(word))
                .collect();
            let read = |at: u32| {
                let word = *words.get((at / 4) as usize)?;
                Some(Instruction {
                    word,
                    op: ppc::lower(word),
                })
            };
            for (slot, _) in words
                .iter()
                .enumerate()
                .filter(|&(slot, _)| slot > 0 && matches!(words[slot - 1], 0x4e80_0020 | 0))
            {
                let pc = slot as u32 * 4;
                if let Some(cursor) = Cursor::recognise(pc, read) {
                    println!("{:#x}: {cursor:?}", start + slot * 4);
                }
            }
        }
    }
}
