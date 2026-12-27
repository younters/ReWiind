//! The operations that the instruction recipes build on, as Wasm. A value is an expression that
//! is written where it is used, so values used once stay on the operand stack.
use super::*;

/// GPR values that straight-line Play code proved constant.
pub(super) type KnownGprs = [Option<u32>; 32];

#[derive(Clone)]
pub(super) enum Val {
    Const(u32),
    Const64(u64),
    Local(u32),
    /// A register, and the count of recipe writes to it that the read follows.
    Read(Reg, u32),
    Op(Rc<Node>),
}

pub(super) struct Node {
    write: fn(&mut FuncBody),
    wide: bool,
    args: Vec<Val>,
}

impl Val {
    fn constant(&self) -> Option<u64> {
        match *self {
            Self::Const(value) => Some(value.into()),
            Self::Const64(value) => Some(value),
            _ => None,
        }
    }

    fn folded(value: u64, wide: bool) -> Self {
        if wide {
            Self::Const64(value)
        } else {
            Self::Const(value as u32)
        }
    }

    fn op(write: fn(&mut FuncBody), wide: bool, args: Vec<Self>) -> Self {
        Self::Op(Rc::new(Node { write, wide, args }))
    }
}

/// What the recipe being emitted needs beyond the registers.
pub(super) struct Recipe {
    /// Shared 32- and 64-bit values so far.
    shared: [usize; 2],
    writes: [u32; 36],
    /// Whether constant results enter `known`.
    pub(super) fold: bool,
    /// The GPR that the next instruction overwrites. A constant result there is not stored.
    pub(super) overwritten: Option<u8>,
}

impl Recipe {
    pub(super) const NEW: Self = Self {
        shared: [0; 2],
        writes: [0; 36],
        fold: false,
        overwritten: None,
    };
}

impl Lowerer<'_> {
    /// An instruction that cannot fault or leave the block.
    pub(super) fn emit_pure(&mut self, op: &Op) {
        self.recipe.shared = [0; 2];
        recipe::emit(self, op);
    }

    pub(super) fn push_operand(&mut self, value: Value) {
        let value = recipe::operand(self, value);
        self.push(&value);
    }

    fn push(&mut self, value: &Val) {
        match value {
            Val::Const(value) => self.f.i32_const(*value as i32),
            Val::Const64(value) => self.f.i64_const(*value as i64),
            Val::Local(local) => self.f.local_get(*local),
            Val::Read(reg, writes) => {
                let now = self.recipe.writes[reg.bit().trailing_zeros() as usize];
                assert_eq!(now, *writes, "{reg:?} was written before this use");
                self.push_reg(*reg);
            }
            Val::Op(node) => {
                for arg in &node.args {
                    self.push(arg);
                }
                (node.write)(&mut self.f);
            }
        }
    }
}

impl Emit for Lowerer<'_> {
    type V = Val;

    fn imm(&mut self, value: u32) -> Val {
        Val::Const(value)
    }

    fn un(&mut self, op: Un, a: Val) -> Val {
        if let Some(a) = a.constant() {
            return Val::folded(op.eval(a), op.wide());
        }
        let write = match op {
            Un::ExtendByte => FuncBody::i32_extend8_s,
            Un::ExtendHalf => FuncBody::i32_extend16_s,
            Un::LeadingZeros => FuncBody::i32_clz,
            Un::TrailingZeros => FuncBody::i32_ctz,
            Un::Zext => FuncBody::i64_extend_i32_u,
            Un::Sext => FuncBody::i64_extend_i32_s,
            Un::Wrap => FuncBody::i32_wrap_i64,
        };
        Val::op(write, op.wide(), vec![a])
    }

    fn bin(&mut self, op: Bin, a: Val, mut b: Val) -> Val {
        if let (Some(a), Some(b)) = (a.constant(), b.constant()) {
            return Val::folded(op.eval(a, b), op.wide());
        }
        if matches!(op, Bin::Shl64 | Bin::Shr64 | Bin::Sar64) {
            b = self.un(Un::Zext, b);
        }
        let write = match op {
            Bin::Add => FuncBody::i32_add,
            Bin::Sub => FuncBody::i32_sub,
            Bin::Mul => FuncBody::i32_mul,
            Bin::Div => FuncBody::i32_div_s,
            Bin::DivUnsigned => FuncBody::i32_div_u,
            Bin::And => FuncBody::i32_and,
            Bin::Or => FuncBody::i32_or,
            Bin::Xor => FuncBody::i32_xor,
            Bin::Shl => FuncBody::i32_shl,
            Bin::Shr => FuncBody::i32_shr_u,
            Bin::Sar => FuncBody::i32_shr_s,
            Bin::Rotl => FuncBody::i32_rotl,
            Bin::Eq => FuncBody::i32_eq,
            Bin::Ne => FuncBody::i32_ne,
            Bin::Less => FuncBody::i32_lt_s,
            Bin::LessUnsigned => FuncBody::i32_lt_u,
            Bin::Add64 => FuncBody::i64_add,
            Bin::Mul64 => FuncBody::i64_mul,
            Bin::Shl64 => FuncBody::i64_shl,
            Bin::Shr64 => FuncBody::i64_shr_u,
            Bin::Sar64 => FuncBody::i64_shr_s,
        };
        Val::op(write, op.wide(), vec![a, b])
    }

    fn select(&mut self, condition: Val, yes: Val, no: Val) -> Val {
        match condition.constant() {
            Some(0) => no,
            Some(_) => yes,
            None => Val::op(FuncBody::select, false, vec![yes, no, condition]),
        }
    }

    fn read(&mut self, reg: Reg) -> Val {
        if self.play.is_some()
            && !self.compact
            && let Reg::Gpr(r) = reg
            && let Some(value) = self.known[usize::from(r)]
        {
            return Val::Const(value);
        }
        Val::Read(reg, self.recipe.writes[reg.bit().trailing_zeros() as usize])
    }

    fn write(&mut self, reg: Reg, value: Val) {
        let known = match (&value, reg) {
            (Val::Const(value), Reg::Gpr(r)) if self.recipe.fold => Some((r, *value)),
            _ => None,
        };
        if known.is_none_or(|(r, _)| self.recipe.overwritten != Some(r)) {
            let (local, offset) = self.reg_slot(reg);
            if local.is_none() {
                self.f.local_get(P_M);
            }
            self.push(&value);
            if local.is_none() {
                self.f.i32_store(2, offset);
            } else {
                self.store_reg_from_stack(reg);
            }
        }
        self.recipe.writes[reg.bit().trailing_zeros() as usize] += 1;
        if let Reg::Gpr(r) = reg {
            self.known[usize::from(r)] = known.map(|(_, value)| value);
        }
    }

    fn share(&mut self, value: Val) -> Val {
        let wide = match &value {
            Val::Read(reg, _) if self.reg_slot(*reg).0.is_none() => false,
            Val::Op(node) => node.wide,
            _ => return value,
        };
        // `store_reg_from_stack` uses `tmp_i32_d`.
        let loc = &self.loc;
        let locals: &[u32] = if wide {
            &[loc.tmp_i64_a, loc.tmp_i64_b]
        } else {
            &[loc.tmp_i32_a, loc.tmp_i32_b, loc.tmp_i32_c, loc.tmp_i32_e]
        };
        let next = &mut self.recipe.shared[usize::from(wide)];
        let local = locals[*next];
        *next += 1;
        self.push(&value);
        self.f.local_set(local);
        Val::Local(local)
    }
}
