//! Structural proofs for counted affine walks. Each address must advance by
//! exactly one iteration's footprint. Data must come from an invariant fill
//! value or the corresponding load in this iteration.
use super::*;
use ppc::{Address, Alu, TransferKind, Value};
use std::cmp::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operation {
    Fill,
    Copy,
    Compare,
}

impl Operation {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Fill => "fill",
            Self::Copy => "copy",
            Self::Compare => "compare",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expr {
    Affine { base: Option<u8>, offset: i32 },
    Loaded(usize),
}

impl Expr {
    fn constant(offset: i32) -> Self {
        Self::Affine { base: None, offset }
    }

    fn reg(reg: u8) -> Self {
        Self::Affine {
            base: Some(reg),
            offset: 0,
        }
    }

    fn minus(self, increment: i32) -> Option<Self> {
        match self {
            Self::Affine { base, offset } => Some(Self::Affine {
                base,
                offset: offset.checked_sub(increment)?,
            }),
            Self::Loaded(_) => None,
        }
    }

    fn add(self, rhs: Self) -> Option<Self> {
        match (self, rhs) {
            (
                Self::Affine { base, offset },
                Self::Affine {
                    base: None,
                    offset: constant,
                },
            )
            | (
                Self::Affine {
                    base: None,
                    offset: constant,
                },
                Self::Affine { base, offset },
            ) => Some(Self::Affine {
                base,
                offset: offset.checked_add(constant)?,
            }),
            _ => None,
        }
    }

    fn stride(self, steps: &[i32; 32]) -> Option<i32> {
        match self {
            Self::Affine { base, .. } => Some(base.map_or(0, |reg| steps[reg as usize])),
            Self::Loaded(_) => None,
        }
    }

    fn eval(self, cpu: &Cpu) -> Checked<u32> {
        match self {
            Self::Affine { base, offset } => Ok(base
                .map_or(0, |reg| cpu.gpr[reg as usize])
                .wrapping_add_signed(offset)),
            Self::Loaded(_) => Err(Reason::Inputs),
        }
    }
}

#[derive(Clone, Copy)]
struct Span {
    first: Expr,
    stride: i32,
    width: u32,
}

impl Span {
    fn bounds(self, cpu: &Cpu, count: u32) -> Checked<(u32, u32)> {
        let first = self.first.eval(cpu)?;
        let other = advance(first, self.stride, count - 1)?;
        let size = self.width.checked_mul(count).ok_or(Reason::Access)?;
        first
            .max(other)
            .checked_add(self.width)
            .ok_or(Reason::Access)?;
        Ok((first.min(other), size))
    }
}

fn advance(value: u32, stride: i32, count: u32) -> Checked<u32> {
    u32::try_from(i64::from(value) + i64::from(stride) * i64::from(count))
        .map_err(|_| Reason::Access)
}

#[derive(Clone, Copy)]
struct Comparison {
    a: Expr,
    b: Expr,
    signed: bool,
}

#[derive(Clone, Copy)]
enum Count {
    Ctr,
    Cr {
        comparison: Comparison,
        strides: (i32, i32),
        bit: u8,
        on: bool,
    },
}

pub(super) struct Kernel {
    pub(super) operation: Operation,
    head: u32,
    latch: u32,
    steps: Vec<(u8, i32)>,
    affine_exit: Option<Vec<ExitLoad>>,
    count: Count,
    destination: Span,
    source: Option<Span>,
    fill: Option<(Expr, u32)>,
    unequal: Option<u32>,
    /// Every load and store moves one byte.
    bytewise: bool,
    /// Each store of one iteration, in program order: its first byte's offset from the
    /// iteration's lowest byte, and its width. The stores run in the loop's direction and
    /// together cover the iteration's bytes once.
    pieces: Vec<(u16, u8)>,
}

struct ExitLoad {
    reg: u8,
    width: u8,
    offset: u32,
}

#[derive(Clone, Copy)]
struct Transfer {
    address: Expr,
    width: u8,
}

struct Body {
    regs: [Expr; 32],
    comparisons: [Option<Comparison>; 8],
    loads: Vec<Transfer>,
    stores: Vec<(Transfer, Expr)>,
    writes_flags: bool,
}

impl Body {
    fn new() -> Self {
        Self {
            regs: std::array::from_fn(|i| Expr::reg(i as u8)),
            comparisons: [None; 8],
            loads: Vec::new(),
            stores: Vec::new(),
            writes_flags: false,
        }
    }

    fn value(&self, v: Value) -> Option<Expr> {
        match v {
            Value::Reg(reg) => Some(self.regs[reg as usize]),
            Value::Imm(n) => Some(Expr::constant(n as i32)),
            Value::Carry => None,
        }
    }

    fn address(&self, address: Address) -> Option<Expr> {
        address
            .base
            .map_or(Expr::constant(0), |r| self.regs[r as usize])
            .add(self.value(address.offset)?)
    }

    fn analyse(&mut self, ins: &Instruction) -> Option<()> {
        match ins.op {
            Op::Assign(op) if !op.carry_in && !op.overflow => {
                let a = self.value(op.a)?;
                let b = self.value(op.b)?;
                let result = match (op.op, a, b) {
                    (Alu::Add, a, b) => a.add(b)?,
                    (Alu::Sub, Expr::Affine { base: None, offset }, b) => b.minus(offset)?,
                    (Alu::Or, a, b) if a == b => a,
                    _ => return None,
                };
                self.regs[op.dst as usize] = result;
                self.writes_flags |= op.record || op.carry_out;
                if op.record {
                    self.comparisons[0] = Some(Comparison {
                        a: result,
                        b: Expr::constant(0),
                        signed: true,
                    });
                }
            }
            Op::Compare {
                field,
                a,
                b,
                signed,
            } => {
                self.writes_flags = true;
                self.comparisons[field as usize] = Some(Comparison {
                    a: self.value(a)?,
                    b: self.value(b)?,
                    signed,
                });
            }
            Op::Memory(op) => {
                let TransferKind::Unsigned(width @ (1 | 2 | 4)) = op.kind else {
                    return None;
                };
                let address = self.address(op.address)?;
                let access = Transfer { address, width };
                if op.store {
                    self.stores.push((access, self.regs[op.register as usize]));
                } else {
                    let id = self.loads.len();
                    self.loads.push(access);
                    self.regs[op.register as usize] = Expr::Loaded(id);
                }
                if op.update {
                    self.regs[op.address.base? as usize] = address;
                }
            }
            Op::Noop { supervisor: false } => {}
            _ => return None,
        }
        Some(())
    }

    fn steps(&self) -> Option<[i32; 32]> {
        let mut steps = [0; 32];
        for (reg, &expr) in self.regs.iter().enumerate() {
            match expr {
                Expr::Affine {
                    base: Some(base),
                    offset,
                } if usize::from(base) == reg => {
                    steps[reg] = offset;
                }
                Expr::Loaded(_) => {}
                _ => return None,
            }
        }
        Some(steps)
    }

    fn stable(&self, expr: Expr) -> bool {
        match expr {
            Expr::Affine {
                base: Some(base), ..
            } => !matches!(self.regs[base as usize], Expr::Loaded(_)),
            Expr::Affine { base: None, .. } => true,
            Expr::Loaded(_) => false,
        }
    }

    fn span(&self, accesses: impl Iterator<Item = Transfer>, steps: &[i32; 32]) -> Option<Span> {
        let mut first: Option<Expr> = None;
        let mut width = 0;
        let mut backwards = false;
        for access in accesses {
            let stride = access.address.stride(steps)?;
            if !self.stable(access.address) || stride == 0 {
                return None;
            }
            if let Some(initial) = first {
                let offset = if backwards {
                    -(width + i32::from(access.width))
                } else {
                    width
                };
                if access.address != initial.add(Expr::constant(offset))? {
                    return None;
                }
            } else {
                backwards = stride < 0;
                first = Some(if backwards {
                    access
                        .address
                        .add(Expr::constant(i32::from(access.width)))?
                } else {
                    access.address
                });
            }
            width += i32::from(access.width);
        }
        let mut first = first?;
        if backwards {
            first = first.minus(width)?;
        }
        let stride = first.stride(steps)?;
        (stride.unsigned_abs() == width as u32).then_some(Span {
            first,
            stride,
            width: width as u32,
        })
    }
}

impl Kernel {
    pub(super) fn width(&self) -> u32 {
        self.destination.width
    }

    pub(super) fn direction(&self) -> i32 {
        self.destination.stride.signum()
    }

    // Only the exact emitter uses this signature. It never creates a runnable
    // kernel, mutates guest state or enables a shortcut.
    pub(super) fn reserved_entry<'a>(
        instruction: impl Fn(u32) -> Option<&'a Instruction>,
        head: u32,
        latch: u32,
        branch: Branch,
    ) -> Option<()> {
        use ppc::Cache;
        if branch.link {
            return None;
        }
        let mut body = Body::new();
        let mut first = None;
        for at in (head..latch).step_by(4) {
            let ins = instruction(at)?;
            match ins.op {
                Op::Cache {
                    kind:
                        Cache::Probe
                        | Cache::InvalidateData
                        | Cache::InvalidateInstruction
                        | Cache::Zero,
                    address,
                } if first.is_none() => {
                    first = Some(body.address(address)?);
                }
                _ => body.analyse(ins)?,
            }
        }
        if !body.loads.is_empty() || !body.stores.is_empty() || first?.stride(&body.steps()?)? != 32
        {
            return None;
        }
        if branch.options & 22 == 16 {
            return Some(());
        }
        let test = body.comparisons[usize::from(branch.condition / 4)]?;
        (branch.options & 20 == 4
            && branch.condition % 4 != 3
            && body.stable(test.a)
            && body.stable(test.b))
        .then_some(())
    }

    pub(super) fn recognise<'a>(
        instruction: impl Fn(u32) -> Option<&'a Instruction>,
        head: u32,
        latch: u32,
        branch: Branch,
    ) -> Option<Self> {
        if branch.link {
            return None;
        }
        let mut body = Body::new();
        let mut unequal = None;
        for address in (head..latch).step_by(4) {
            let ins = instruction(address)?;
            if let Op::Branch(test) = ins.op
                && unequal.is_none()
                && !test.link
                && test.options & 28 == 4
                && test.condition % 4 == 2
                && test.direct(address).is_some_and(|target| target > latch)
                && let Some(Comparison {
                    a: Expr::Loaded(a),
                    b: Expr::Loaded(b),
                    ..
                }) = body.comparisons[usize::from(test.condition / 4)]
                && a != b
                && body.loads.len() == 2
            {
                unequal = Some(address);
            } else {
                body.analyse(ins)?;
            }
        }
        let steps = body.steps()?;
        let count = if branch.options & 22 == 16 {
            Count::Ctr
        } else if branch.options & 20 == 4 && branch.condition % 4 != 3 {
            let comparison = body.comparisons[usize::from(branch.condition / 4)]?;
            if !body.stable(comparison.a) || !body.stable(comparison.b) {
                return None;
            }
            Count::Cr {
                comparison,
                strides: (comparison.a.stride(&steps)?, comparison.b.stride(&steps)?),
                bit: branch.condition % 4,
                on: branch.options & 8 != 0,
            }
        } else {
            return None;
        };
        let (operation, destination, source, fill) = if unequal.is_some() {
            let [left, right] = body.loads.as_slice() else {
                return None;
            };
            if !body.stores.is_empty() || left.width != 1 || right.width != 1 {
                return None;
            }
            let left = body.span(std::iter::once(*left), &steps)?;
            let right = body.span(std::iter::once(*right), &steps)?;
            if left.stride != 1 || right.stride != 1 {
                return None;
            }
            (Operation::Compare, left, Some(right), None)
        } else {
            let destination = body.span(body.stores.iter().map(|&(access, _)| access), &steps)?;
            if body.loads.is_empty() {
                let value = body.stores.first()?.1;
                if !body.stable(value)
                    || value.stride(&steps)? != 0
                    || body.stores.iter().any(|&(_, stored)| stored != value)
                {
                    return None;
                }
                let width = body.stores.iter().map(|(access, _)| access.width).max()?;
                let mask = u32::MAX >> (32 - 8 * width);
                (Operation::Fill, destination, None, Some((value, mask)))
            } else {
                let source = body.span(body.loads.iter().copied(), &steps)?;
                if source.stride != destination.stride
                    || body.loads.len() != body.stores.len()
                    || body.stores.iter().zip(&body.loads).enumerate().any(
                        |(i, ((store, expr), load))| {
                            *expr != Expr::Loaded(i) || store.width != load.width
                        },
                    )
                {
                    return None;
                }
                (Operation::Copy, destination, Some(source), None)
            }
        };
        let affine_exit = if matches!(count, Count::Ctr) && !body.writes_flags && unequal.is_none()
        {
            let mut loads = Vec::new();
            for (reg, expr) in body.regs.into_iter().enumerate() {
                if let Expr::Loaded(id) = expr {
                    let transfer = body.loads[id];
                    let Expr::Affine { offset: first, .. } = source?.first else {
                        return None;
                    };
                    let Expr::Affine { offset, .. } = transfer.address else {
                        return None;
                    };
                    loads.push(ExitLoad {
                        reg: reg as u8,
                        width: transfer.width,
                        offset: u32::try_from(offset - first).ok()?,
                    });
                }
            }
            Some(loads)
        } else {
            None
        };
        let mut pieces = Vec::with_capacity(body.stores.len());
        let mut covered = 0u32;
        for (store, _) in &body.stores {
            let width = u32::from(store.width);
            let offset = if destination.stride < 0 {
                destination.width.checked_sub(covered + width)?
            } else {
                covered
            };
            pieces.push((u16::try_from(offset).ok()?, store.width));
            covered += width;
        }
        Some(Self {
            operation,
            head,
            latch,
            steps: steps
                .into_iter()
                .enumerate()
                .filter_map(|(reg, step)| (step != 0).then_some((reg as u8, step)))
                .collect(),
            affine_exit,
            count,
            destination,
            source,
            fill,
            unequal,
            bytewise: body.loads.iter().all(|load| load.width == 1)
                && body.stores.iter().all(|(store, _)| store.width == 1),
            pieces,
        })
    }

    fn iterations(&self, cpu: &Cpu) -> Checked<u32> {
        let Count::Cr {
            comparison: cmp,
            strides: (sa, sb),
            bit,
            on,
        } = self.count
        else {
            return (cpu.ctr != 0).then_some(cpu.ctr).ok_or(Reason::Inputs);
        };
        let a = cmp.a.eval(cpu)?;
        let b = cmp.b.eval(cpu)?;
        let (sa, sb) = (i64::from(sa), i64::from(sb));
        let n = |x: u32| {
            if cmp.signed {
                i64::from(x as i32)
            } else {
                i64::from(x)
            }
        };
        let delta = n(a) - n(b);
        let step = sa - sb;
        let matches = |delta: i64| {
            let order = [Ordering::Less, Ordering::Greater, Ordering::Equal][bit as usize];
            (delta.cmp(&0) == order) == on
        };
        if !matches(delta) {
            return Ok(1);
        }
        if step == 0 {
            return Err(Reason::Inputs);
        }
        // The truth value can change only at or immediately after the zero crossing.
        let crossing = -delta / step;
        let extra = [1, crossing - 1, crossing, crossing + 1, crossing + 2]
            .into_iter()
            .filter(|&i| i > 0 && !matches(delta + step * i))
            .min()
            .ok_or(Reason::Inputs)?;
        let fits = |v: i64| {
            if cmp.signed {
                i32::try_from(v).is_ok()
            } else {
                u32::try_from(v).is_ok()
            }
        };
        let final_value = |start: u32, stride: i64| {
            stride
                .checked_mul(extra)
                .and_then(|inc| n(start).checked_add(inc))
        };
        if !final_value(a, sa).is_some_and(fits) || !final_value(b, sb).is_some_and(fits) {
            return Err(Reason::Inputs);
        }
        u32::try_from(extra + 1).map_err(|_| Reason::Inputs)
    }

    pub(super) fn prepare(&self, machine: &Machine, proof: &Proof, plan: &mut Plan) -> Checked<()> {
        let maximum = self.iterations(&plan.trial.cpu)?;
        let mut count = maximum;
        if self.operation == Operation::Compare {
            let left = self.destination.first.eval(&plan.trial.cpu)?;
            let right = self
                .source
                .ok_or(Reason::Inputs)?
                .first
                .eval(&plan.trial.cpu)?;
            if plan.comparison.is_some()
                || maximum != machine.cpu.gpr[5]
                || left != machine.cpu.gpr[3]
                || right != machine.cpu.gpr[4]
            {
                return Err(Reason::Inputs);
            }
            let cycles = u64::from(machine.config.cycles_per_instruction);
            let body_size = u64::from((self.latch - self.head) / 4 + 1);
            let room = machine
                .back_limit
                .saturating_sub(machine.time)
                .saturating_sub(1)
                / cycles;
            let capacity = room.saturating_sub(u64::from(plan.instructions)) / body_size;
            let inspect = u64::from(maximum).min(capacity).min(u64::from(MAX_RETIRED)) as u32;
            if inspect == 0 {
                return Err(Reason::Observation);
            }
            let (examined, difference) =
                machine.library_compare(&mut plan.context.mapping.spans, left, right, inspect)?;
            if difference == 0 && inspect < maximum {
                return Err(Reason::Observation);
            }
            plan.bytes += u64::from(maximum);
            plan.examined += u64::from(examined);
            plan.comparison = Some((left, right, difference));
            count = examined;
        }
        let body_size = (self.latch - self.head) / 4 + 1;
        if count > MAX_RETIRED.saturating_sub(plan.instructions) / body_size {
            return Err(Reason::Observation);
        }
        let skipped = (count - 1).checked_mul(body_size).ok_or(Reason::Inputs)?;
        // Guard the entire iteration interval before inspecting any payload.
        let end = machine.time.saturating_add(
            (u64::from(plan.instructions) + u64::from(skipped) + u64::from(body_size))
                * u64::from(machine.config.cycles_per_instruction),
        );
        if end >= machine.back_limit {
            return Err(Reason::Observation);
        }
        let destination = self.destination;
        let (effective, size) = destination.bounds(&plan.trial.cpu, count)?;
        let mut copy = None;
        match self.operation {
            Operation::Fill => {
                let (fill, mask) = self.fill.ok_or(Reason::Inputs)?;
                let value = fill.eval(&plan.trial.cpu)?;
                let byte = value as u8;
                if (value ^ (u32::from(byte) * 0x0101_0101)) & mask != 0 {
                    return Err(Reason::Inputs);
                }
                let physical =
                    machine.library_span(&mut plan.context.mapping.spans, effective, size, true)?;
                plan.add_write(Effect::Fill {
                    effective,
                    physical,
                    size,
                    byte,
                    descending: destination.stride < 0,
                })?;
                plan.bytes += u64::from(size);
            }
            Operation::Compare => {}
            Operation::Copy => {
                let (source_ea, _) = self
                    .source
                    .ok_or(Reason::Inputs)?
                    .bounds(&plan.trial.cpu, count)?;
                let source = machine.library_span(
                    &mut plan.context.mapping.spans,
                    source_ea,
                    size,
                    false,
                )?;
                let physical =
                    machine.library_span(&mut plan.context.mapping.spans, effective, size, true)?;
                let overlaps = physical.abs_diff(source) < size;
                // Wide/unrolled pieces can have intra-iteration dependencies. The
                // overlapping subset is limited to the proved scalar byte order.
                if overlaps
                    && (!proof.directional_copy
                        || self.width() != 1
                        || physical != source && (physical > source) == (destination.stride > 0))
                {
                    return Err(Reason::Alias);
                }
                let class = if physical == source {
                    3
                } else if overlaps {
                    2
                } else {
                    1
                };
                plan.context.path.push((self.head, class));
                plan.add_write(Effect::Copy {
                    source_ea,
                    source,
                    effective,
                    physical,
                    size,
                    descending: destination.stride < 0,
                })?;
                plan.bytes += u64::from(size);
                copy = Some((source_ea, source));
            }
        }
        plan.context.path.push((
            self.head,
            (u8::from(count == 1) << 7)
                | (u8::from(self.destination.stride < 0) << 6)
                | ((effective & 31) as u8 & (self.width().min(32) as u8 - 1)),
        ));
        if let Some(loads) = &self.affine_exit {
            if let Some((_, source)) = copy {
                let source_end = if self.destination.stride > 0 {
                    size - self.width()
                } else {
                    0
                };
                for load in loads {
                    plan.trial.cpu.gpr[load.reg as usize] =
                        load_word(machine, source + source_end + load.offset, load.width)?;
                }
            }
            self.advance_registers(&mut plan.trial.cpu, count);
            plan.trial.cpu.ctr = 0;
            plan.trial.cpu.pc = self.latch + 4;
            plan.retire(skipped, skipped != 0);
            plan.retire(body_size, false);
            return Ok(());
        }
        self.advance_registers(&mut plan.trial.cpu, count - 1);
        if matches!(self.count, Count::Ctr) {
            plan.trial.cpu.ctr = maximum - count + 1;
        }
        plan.retire(skipped, skipped != 0);
        for at in (self.head..=self.latch).step_by(4) {
            let op = &proof.slot(at).ok_or(Reason::Structure)?.instruction.op;
            match *op {
                Op::Memory(transfer) => {
                    let address = transfer.address.get(&plan.trial.cpu);
                    if !transfer.store {
                        let TransferKind::Unsigned(width) = transfer.kind else {
                            return Err(Reason::Inputs);
                        };
                        let physical = if let Some((base, source)) = copy {
                            source + address.checked_sub(base).ok_or(Reason::Access)?
                        } else {
                            machine.library_span(
                                &mut plan.context.mapping.spans,
                                address,
                                u32::from(width),
                                false,
                            )?
                        };
                        plan.trial.cpu.gpr[transfer.register as usize] =
                            load_word(machine, physical, width)?;
                    }
                    if transfer.update {
                        plan.trial.cpu.gpr[transfer.address.base.ok_or(Reason::Inputs)? as usize] =
                            address;
                    }
                    plan.trial.cpu.pc = at + 4;
                    plan.retire(1, false);
                }
                _ => plan.step(at, op)?,
            }
            if self.unequal == Some(at) && plan.trial.cpu.pc != at + 4 {
                if plan.comparison.is_some_and(|(_, _, delta)| delta != 0) {
                    plan.context.path.push((self.head, 0xff));
                    return Ok(());
                }
                return Err(Reason::Inputs);
            }
        }
        if plan.trial.cpu.pc != self.latch + 4 {
            return Err(Reason::Inputs);
        }
        Ok(())
    }

    fn advance_registers(&self, cpu: &mut Cpu, count: u32) {
        for &(reg, stride) in &self.steps {
            let value = &mut cpu.gpr[reg as usize];
            *value = value.wrapping_add_signed(stride.wrapping_mul(count as i32));
        }
    }
}

fn load_word(machine: &Machine, physical: u32, width: u8) -> Checked<u32> {
    let bytes = machine
        .ram_backing(physical, width as usize)
        .ok_or(Reason::Access)?;
    Ok(match bytes {
        [a] => u32::from(*a),
        [a, b] => u32::from(u16::from_be_bytes([*a, *b])),
        [a, b, c, d] => u32::from_be_bytes([*a, *b, *c, *d]),
        _ => return Err(Reason::Structure),
    })
}

/// Spec 05b §2.1 and §2.2: counted byte-copy and fill loops inside any function.
impl Kernel {
    /// A copy whose loads and stores each move one byte, with no early exit (§2.1).
    pub(super) fn byte_copy(&self) -> bool {
        self.operation == Operation::Copy && self.bytewise && self.unequal.is_none()
    }

    /// A loop that only stores one invariant register, as bytes, halfwords or words that
    /// together write a contiguous run each iteration, with no early exit (§2.2).
    pub(super) fn fill_loop(&self) -> bool {
        self.operation == Operation::Fill && self.unequal.is_none() && !self.pieces.is_empty()
    }

    /// The report class of a loop `byte_copy` or `fill_loop` accepts.
    pub(super) fn loop_class(&self) -> &'static str {
        if self.operation == Operation::Fill {
            FILL_LOOP_CLASS
        } else {
            COPY_LOOP_CLASS
        }
    }

    /// The stores of one iteration, as `pieces` records them.
    pub(super) fn pieces(&self) -> &[(u16, u8)] {
        &self.pieces
    }

    /// The fewest iterations an entry must have left for the runtime to take it: enough to
    /// move `MEM_LOOP_MIN_BYTES` and, for a fill, to replace `MEM_LOOP_MIN_INSTRUCTIONS`
    /// guest instructions. Byte copies keep the byte bound alone: an unrolled copy with
    /// update forms retires fewer than three instructions a byte, and §2.1's minimum is
    /// in bytes.
    pub(super) fn minimum_iterations(&self) -> u32 {
        let bytes = MEM_LOOP_MIN_BYTES.div_ceil(self.width());
        if self.operation != Operation::Fill {
            return bytes;
        }
        let body = (self.latch - self.head) / 4 + 1;
        bytes.max(MEM_LOOP_MIN_INSTRUCTIONS.div_ceil(body))
    }

    /// The test translated code can make at the backward branch, where the registers are
    /// those `iterations` reads at the head, that fails only when `plan_loop` would reject
    /// the entry as below break-even: when the loop has fewer than `minimum_iterations`
    /// iterations left.
    ///
    /// - Counted by CTR, the iterations left are CTR.
    /// - Counted until `a` equals `b` (an equality bit, branching while clear), with `a - b`
    ///   moving by `step` each iteration: write `u = (a - b) * -sign(step)` modulo 2^32.
    ///   `iterations` gives 1 when `a - b` is 0 and `1 + u / |step|` when `u` is a positive
    ///   multiple of `|step|`; for other values in range it finds no exit and rejects the
    ///   entry. The true difference lies strictly between -2^32 and 2^32, so a `u` below the
    ///   bound is the true value or the true value plus 2^32, which has no exit either. So
    ///   `u < (minimum - 1) * |step|` holds only for rejected entries.
    pub(super) fn loop_gate(&self) -> Option<MemLoopGate> {
        let minimum = self.minimum_iterations();
        match self.count {
            Count::Ctr => Some(MemLoopGate::Ctr { minimum }),
            Count::Cr {
                comparison,
                strides: (sa, sb),
                bit: 2,
                on: false,
            } => {
                let operand = |expr: Expr| match expr {
                    Expr::Affine { base, offset } => Some((base, offset)),
                    Expr::Loaded(_) => None,
                };
                let step = i64::from(sa) - i64::from(sb);
                let below = u32::try_from(i64::from(minimum.checked_sub(1)?) * step.abs()).ok()?;
                (step != 0 && below != 0).then_some(MemLoopGate::Difference {
                    a: operand(comparison.a)?,
                    b: operand(comparison.b)?,
                    negate: step > 0,
                    below,
                })
            }
            Count::Cr { .. } => None,
        }
    }

    /// Plan the iterations of the loop entered at its head with the trial registers of
    /// `plan` that run before the slice countdown `budget` is spent. `body` holds the
    /// instructions from the head to the backward branch.
    ///
    /// Translated code tests the countdown at each block and services at the backward
    /// branch once it has run out, so iterations that leave some of it would service
    /// nothing there. The plan covers only those; the next iteration runs as guest code and
    /// meets the service point where it would have without this class.
    pub(super) fn plan_loop(
        &self,
        machine: &Machine,
        body: &[Instruction],
        budget: u64,
        plan: &mut Plan,
    ) -> Checked<()> {
        let total = self.iterations(&plan.trial.cpu)?;
        if total < self.minimum_iterations() {
            return Err(Reason::TooLittleWork);
        }
        let body_size = (self.latch - self.head) / 4 + 1;
        let iteration = u64::from(body_size) * u64::from(machine.config.cycles_per_instruction);
        let count = if iteration == 0 || u64::from(total) * iteration < budget {
            total
        } else {
            u32::try_from(budget.saturating_sub(1) / iteration)
                .unwrap_or(u32::MAX)
                .min(total)
        };
        if count == 0 {
            return Err(Reason::Observation);
        }
        let instructions = count.checked_mul(body_size).ok_or(Reason::Observation)?;
        let (effective, size) = self.destination.bounds(&plan.trial.cpu, count)?;
        let ascending = self.destination.stride > 0;
        let split = count < total;
        let mut copy = None;
        if self.operation == Operation::Fill {
            let fill = self.plan_fill(machine, effective, size, plan)?;
            plan.add_write(fill)?;
            plan.context.path.push((
                self.head,
                (u8::from(!ascending) << 1) | (u8::from(split) << 2),
            ));
        } else {
            let source_span = self.source.ok_or(Reason::Structure)?;
            let (source_ea, _) = source_span.bounds(&plan.trial.cpu, count)?;
            let source =
                machine.copy_loop_span(&mut plan.context.mapping.spans, source_ea, size, false)?;
            let physical =
                machine.copy_loop_span(&mut plan.context.mapping.spans, effective, size, true)?;
            let overlaps = physical.abs_diff(source) < size;
            // The loop copies the original source bytes, as an overlap-safe host copy does,
            // when it never reads a byte it has already written: walking up with the
            // destination below the source, or walking down with it above. Loads and stores
            // each run in the loop's direction and a byte is stored after it is loaded, so
            // this holds within an unrolled iteration too. Any other overlap replicates a
            // pattern and runs as guest code.
            let never_rereads = if ascending {
                physical < source
            } else {
                physical > source
            };
            if overlaps && !never_rereads {
                return Err(Reason::Alias);
            }
            plan.context.path.push((
                self.head,
                u8::from(overlaps) | (u8::from(!ascending) << 1) | (u8::from(split) << 2),
            ));
            plan.add_write(Effect::Copy {
                source_ea,
                source,
                effective,
                physical,
                size,
                descending: !ascending,
            })?;
            copy = Some((source_ea, source));
        }
        plan.bytes = u64::from(size);
        plan.iterations = u64::from(count);
        plan.split = split;
        plan.instructions = instructions;

        // Every register ends as the last iteration leaves it.
        self.advance_registers(&mut plan.trial.cpu, count - 1);
        if matches!(self.count, Count::Ctr) {
            plan.trial.cpu.ctr = plan.trial.cpu.ctr.wrapping_sub(count - 1);
        }
        for (index, ins) in body.iter().enumerate() {
            let at = self.head + 4 * index as u32;
            plan.trial.cpu.pc = at;
            if let Op::Memory(transfer) = ins.op {
                let address = transfer.address.get(&plan.trial.cpu);
                if !transfer.store {
                    // In either allowed order no earlier store reaches a byte loaded later,
                    // so each load sees the byte from before the copy.
                    let (source_ea, source) = copy.ok_or(Reason::Structure)?;
                    let offset = address.wrapping_sub(source_ea);
                    if offset >= size {
                        return Err(Reason::Inputs);
                    }
                    plan.trial.cpu.gpr[transfer.register as usize] =
                        load_word(machine, source + offset, 1)?;
                }
                if transfer.update {
                    plan.trial.cpu.gpr[transfer.address.base.ok_or(Reason::Structure)? as usize] =
                        address;
                }
                plan.trial.cpu.pc = at + 4;
            } else {
                ppc::evaluate(&mut plan.trial, &ins.op).map_err(|_| Reason::Inputs)?;
            }
        }
        let expected = if split { self.head } else { self.latch + 4 };
        if plan.trial.cpu.pc != expected {
            return Err(Reason::Inputs);
        }
        Ok(())
    }

    /// The fill of `size` bytes from `effective` the iterations make (§2.2), with the bytes
    /// of one iteration in `plan.pattern`. A big-endian store writes the low bytes of the
    /// invariant register, so every iteration writes the same bytes, from its lowest byte;
    /// the span begins at an iteration's lowest byte, so the pattern repeats from there.
    /// Pending GX copies may lie under the span: the fill resolves them as its stores would.
    fn plan_fill(
        &self,
        machine: &Machine,
        effective: u32,
        size: u32,
        plan: &mut Plan,
    ) -> Checked<Effect> {
        let (value, _) = self.fill.ok_or(Reason::Structure)?;
        let bytes = value.eval(&plan.trial.cpu)?.to_be_bytes();
        plan.pattern.clear();
        plan.pattern.resize(self.width() as usize, 0);
        for &(offset, width) in &self.pieces {
            let (offset, width) = (usize::from(offset), usize::from(width));
            plan.pattern[offset..offset + width].copy_from_slice(&bytes[4 - width..]);
        }
        let physical = machine.fill_loop_span(&mut plan.context.mapping.spans, effective, size)?;
        Ok(Effect::Fill {
            effective,
            physical,
            size,
            byte: plan.pattern[0],
            descending: self.destination.stride < 0,
        })
    }
}
