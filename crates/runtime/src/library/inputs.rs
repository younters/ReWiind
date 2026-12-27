//! Live guest inputs for memoizing paths that already fell back. Only operations
//! whose prediction reads no payload RAM use the memo.
use super::*;
use ppc::{Address, Value};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Registers {
    gpr: u32,
    cr: u32,
    xer: u32,
    ctr: bool,
}

impl Registers {
    fn union(self, other: Self) -> Self {
        Self {
            gpr: self.gpr | other.gpr,
            cr: self.cr | other.cr,
            xer: self.xer | other.xer,
            ctr: self.ctr || other.ctr,
        }
    }

    fn without(self, other: Self) -> Self {
        Self {
            gpr: self.gpr & !other.gpr,
            cr: self.cr & !other.cr,
            xer: self.xer & !other.xer,
            ctr: self.ctr && !other.ctr,
        }
    }

    fn value(&mut self, value: Value) {
        match value {
            Value::Reg(reg) => self.gpr |= 1 << reg,
            Value::Carry => self.xer |= ppc::XER_CA,
            Value::Imm(_) => {}
        }
    }

    fn address(&mut self, address: Address) {
        self.value(address.offset);
        if let Some(base) = address.base {
            self.value(Value::Reg(base));
        }
    }

    fn record(&mut self, writes: &mut Self, field: u8) {
        self.xer |= ppc::XER_SO;
        writes.cr |= 15 << (28 - 4 * field);
    }
}

#[derive(Default)]
pub(super) struct Inputs {
    registers: Registers,
    entry: u32,
}

impl Inputs {
    pub(super) fn analyse(instructions: &BTreeMap<u32, Instruction>, entry: u32) -> Self {
        let mut live = BTreeMap::new();
        for _ in 0..=instructions.len() {
            let mut changed = false;
            for (&pc, ins) in instructions.iter().rev() {
                let next = pc.wrapping_add(4);
                let at = |pc| live.get(&pc).copied().unwrap_or_default();
                let mut uses = Registers::default();
                let mut writes = Registers::default();
                let mut after = at(next);
                match ins.op {
                    Op::Assign(op) => {
                        uses.value(op.a);
                        uses.value(op.b);
                        uses.xer |= if op.carry_in { ppc::XER_CA } else { 0 };
                        writes.gpr |= 1 << op.dst;
                        if op.carry_out {
                            writes.xer |= ppc::XER_CA;
                        }
                        if op.record {
                            uses.record(&mut writes, 0);
                        }
                    }
                    Op::Compare { field, a, b, .. } => {
                        uses.value(a);
                        uses.value(b);
                        uses.record(&mut writes, field);
                    }
                    Op::Rotate {
                        dst,
                        src,
                        shift,
                        insert,
                        record,
                        ..
                    } => {
                        uses.value(Value::Reg(src));
                        uses.value(shift);
                        if insert {
                            uses.value(Value::Reg(dst));
                        }
                        writes.gpr |= 1 << dst;
                        if record {
                            uses.record(&mut writes, 0);
                        }
                    }
                    Op::CrField { dst, src } => {
                        uses.cr = 15 << (28 - src * 4);
                        writes.cr = 15 << (28 - dst * 4);
                    }
                    Op::CrBit { dst, a, b, .. } => {
                        uses.cr = (1 << (31 - a)) | (1 << (31 - b));
                        writes.cr = 1 << (31 - dst);
                    }
                    Op::Branch(b) => {
                        if b.options & 4 == 0 {
                            uses.ctr = true;
                        }
                        if b.options & 16 == 0 {
                            uses.cr = 1 << (31 - b.condition);
                        }
                        if returns(b) || b.options & 20 == 20 {
                            after = Registers::default();
                        }
                        if let Some(target) = b.direct(pc) {
                            after = after.union(at(target));
                        }
                    }
                    Op::Cache { address, .. } => uses.address(address),
                    Op::Memory(op) => {
                        uses.address(op.address);
                        if op.store {
                            uses.value(Value::Reg(op.register));
                        } else {
                            writes.gpr = 1 << op.register;
                        }
                        if op.update
                            && let Some(base) = op.address.base
                        {
                            writes.gpr |= 1 << base;
                        }
                    }
                    Op::Special {
                        reg,
                        special: Special::Spr(9),
                        write,
                    } => {
                        uses.ctr = !write;
                        writes.ctr = write;
                        if write {
                            uses.value(Value::Reg(reg));
                        } else {
                            writes.gpr = 1 << reg;
                        }
                    }
                    _ => {}
                }
                let before = uses.union(after.without(writes));
                changed |= live.insert(pc, before) != Some(before);
            }
            if !changed {
                break;
            }
        }
        let mut registers = live.get(&entry).copied().unwrap_or_default();
        // The memory argument convention is also checked at the return.
        registers.gpr |= (1 << 3) | (1 << 4) | (1 << 5);
        Self { registers, entry }
    }

    fn near_link(&self, cpu: &Cpu) -> u32 {
        let link = cpu.lr & !3;
        if link.wrapping_sub(self.entry) < MAX_CODE {
            link
        } else {
            0
        }
    }

    fn mode(cpu: &Cpu) -> u32 {
        cpu.msr & (ppc::MSR_DR | ppc::MSR_PR | ppc::MSR_IR)
    }
}

pub(super) struct Memo {
    gpr: [u32; 32],
    cr: u32,
    xer: u32,
    ctr: u32,
    link: u32,
    mode: u32,
    data: crate::memory::DbatKey,
    pub(super) reason: Reason,
    pub(super) work: Work,
}

impl Memo {
    pub(super) fn new(machine: &Machine, inputs: &Inputs, reason: Reason, work: Work) -> Self {
        let cpu = &machine.cpu;
        Self {
            gpr: cpu.gpr,
            cr: cpu.cr & inputs.registers.cr,
            xer: cpu.xer & inputs.registers.xer,
            ctr: cpu.ctr,
            link: inputs.near_link(cpu),
            mode: Inputs::mode(cpu),
            data: machine.dbat_key,
            reason,
            work,
        }
    }

    pub(super) fn matches(&self, machine: &Machine, inputs: &Inputs) -> bool {
        let cpu = &machine.cpu;
        if self.mode != Inputs::mode(cpu)
            || self.link != inputs.near_link(cpu)
            || self.cr != cpu.cr & inputs.registers.cr
            || self.xer != cpu.xer & inputs.registers.xer
            || inputs.registers.ctr && self.ctr != cpu.ctr
            || !machine.dbat_valid
            || self.data != machine.dbat_key
        {
            return false;
        }
        let mut regs = inputs.registers.gpr;
        while regs != 0 {
            let reg = regs.trailing_zeros() as usize;
            if self.gpr[reg] != cpu.gpr[reg] {
                return false;
            }
            regs &= regs - 1;
        }
        true
    }
}
