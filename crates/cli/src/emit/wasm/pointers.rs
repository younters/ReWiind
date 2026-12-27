//! One RAM check per base register and block (spec 05 §10.3, memory groups). The first access
//! through a base checks every address the block reaches from it and keeps the host pointer in
//! a local. Later accesses test only that local, and use the shared helper when it is zero.
use super::*;
use crate::emit::analysis::{
    pointers::{self, Limits, Place, PointerPlan, Root},
    registers::int_masks,
};
use crate::emit::wasm::I32;

/// The farthest addresses that one check covers, and the same for stores, whose watched
/// blocks are read in one load.
const LIMITS: Limits = Limits {
    span: 4096,
    store_span: 512,
    copies: true,
    multiples: true,
};

/// A block's pointer plan and the locals its checks opened.
#[derive(Debug, Default)]
pub(super) struct Pointers {
    pub plan: PointerPlan,
    /// The locals with the host pointers of the start of each root's span, for loads and for
    /// stores. Zero sends the access to the shared helper.
    open: Vec<Option<(u32, u32)>>,
    /// The instruction being emitted.
    pub now: usize,
}

/// Follow the addresses that `ops`, the body of one block, builds from its registers.
pub(super) fn plan_pointers(ops: &[Instruction]) -> Pointers {
    let plan = pointers::plan_pointers(ops, &LIMITS);
    Pointers {
        open: vec![None; plan.roots.len()],
        plan,
        now: 0,
    }
}

impl Lowerer<'_> {
    /// The place of the access at `index`, if a group that starts at `start` can reach it.
    pub(super) fn pointer_place(&self, start: usize, index: usize) -> Option<Place> {
        let place = self.pointers.plan.at.get(index).copied().flatten()?;
        let open = self.pointers.open[place.0].is_some();
        (open || self.pointer_holder(start, place.0).is_some()).then_some(place)
    }

    /// A register that holds an address with a known distance from `root` before `index`,
    /// unless the root's span is known not to be RAM.
    fn pointer_holder(&self, index: usize, root: usize) -> Option<(u8, i32)> {
        let holds = &self.pointers.plan.holds[index];
        let holder = (0..32u8).find(|&r| holds[usize::from(r)].0 == root)?;
        let from = holds[usize::from(holder)].1;
        (!self.pointer_banks(holder, from, root).is_empty()).then_some((holder, from))
    }

    /// The RAM banks that `root`'s span may lie in, given a register that holds the address
    /// `from` bytes from it: whether each is MEM2, its base, and the last offset to start at.
    fn pointer_banks(&self, holder: u8, from: i32, root: usize) -> Vec<(bool, u32, u32)> {
        let span = &self.pointers.plan.roots[root].span;
        let start = self.known[usize::from(holder)]
            .map(|value| value.wrapping_add_signed(span.start.wrapping_sub(from)) & 0xbfff_ffff);
        let mut banks = vec![(false, 0x8000_0000, 0x0180_0000)];
        if self.wii {
            banks.push((true, 0x9000_0000, self.lay.mem2_fast_len));
        }
        banks.retain_mut(|(_, base, size)| {
            let last = size.checked_sub((span.end - span.start) as u32);
            *size = last.unwrap_or(0);
            last.is_some_and(|last| start.is_none_or(|start| start.wrapping_sub(*base) <= last))
        });
        banks
    }

    /// The distance from `root` that its pointer holds the address of.
    pub(super) fn pointer_start(&self, root: usize) -> i32 {
        self.pointers.plan.roots[root].span.start
    }

    /// The local to address `place` through, with the offset from it. The local is zero when
    /// the access needs the shared helper.
    pub(super) fn pointer(&self, (root, at): Place, store: bool) -> (u32, u32) {
        let (load, stored) = self.pointers.open[root].expect("open pointer");
        (
            if store { stored } else { load },
            (at - self.pointer_start(root)) as u32,
        )
    }

    /// Check everything the block reaches from `root`. `index` is the next instruction.
    pub(super) fn open_pointer(&mut self, index: usize, root: usize) {
        if self.pointers.open[root].is_some() {
            return;
        }
        let (holder, from) = self.pointer_holder(index, root).expect("address holder");
        let Root {
            span,
            stores,
            aligned,
            loads,
            formats,
            ..
        } = self.pointers.plan.roots[root].clone();
        let load = self.f.alloc_local(I32);
        let store = if loads && stores.is_some() {
            self.f.alloc_local(I32)
        } else {
            load
        };
        self.pointers.open[root] = Some((load, store));
        let (address, offset) = (self.loc.tmp_i32_b, self.loc.tmp_i32_c);
        self.f.i32_const(0);
        self.f.local_set(load);
        if store != load {
            self.f.i32_const(0);
            self.f.local_set(store);
        }
        let ready = self.f.block(BlockType::Empty);
        self.push_reg(Reg::Gpr(holder));
        if span.start != from {
            self.f.i32_const(span.start.wrapping_sub(from));
            self.f.i32_add();
        }
        self.f.local_set(address);
        if let Some(modulo) = aligned {
            self.f.local_get(address);
            let shift = modulo.wrapping_sub(span.start) & 3;
            if shift != 0 {
                self.f.i32_const(shift);
                self.f.i32_add();
            }
            self.f.i32_const(3);
            self.f.i32_and();
            if formats != 0 {
                self.mload_i32(self.lay.spr + 4 * 912);
                self.f.i32_const(formats as i32);
                self.f.i32_and();
                self.f.i32_or();
            }
            self.f.br_if_rare(self.f.rel_depth(ready));
        }
        for (mem2, base, limit) in self.pointer_banks(holder, from, root) {
            let (read_bit, store_bit, memory, watched) = if mem2 {
                let read = self.lay.checked_read2;
                (read, 8, self.loc.mem2, self.loc.watched2)
            } else {
                let read = self.lay.checked_read1;
                (read, 2, self.loc.mem1, self.loc.watched1)
            };
            let need =
                if loads { read_bit } else { 0 } | if stores.is_some() { store_bit } else { 0 };
            self.f.local_get(address);
            self.f.i32_const(0xbfff_ffffu32 as i32);
            self.f.i32_and();
            self.f.i32_const(base as i32);
            self.f.i32_sub();
            self.f.local_tee(offset);
            self.f.i32_const(limit as i32);
            self.f.i32_le_u();
            self.f.local_get(self.loc.mem_mask);
            self.f.i32_const(need as i32);
            self.f.i32_and();
            self.f.i32_const(need as i32);
            self.f.i32_eq();
            self.f.i32_and();
            self.f.if_(BlockType::Empty);
            if loads {
                self.f.args(&[memory, offset]);
                self.f.i32_add();
                self.f.local_set(load);
            }
            if let Some(stores) = &stores {
                // One bit for each 32-byte block.
                let blocks = (stores.end - stores.start + 62) / 32;
                let skip = stores.start - span.start;
                self.f.i32_const(0);
                self.f.args(&[memory, offset]);
                self.f.i32_add();
                self.f.local_get(offset);
                if skip != 0 {
                    self.f.i32_const(skip);
                    self.f.i32_add();
                }
                self.f.local_tee(self.loc.tmp_i32_a);
                self.f.i32_const(8);
                self.f.i32_shr_u();
                self.f.local_get(watched);
                self.f.i32_add();
                if blocks + 7 <= 16 {
                    self.f.i32_load16_u(0, 0);
                } else {
                    self.f.i32_load(0, 0);
                }
                self.f.local_get(self.loc.tmp_i32_a);
                self.f.i32_const(5);
                self.f.i32_shr_u();
                self.f.i32_const(7);
                self.f.i32_and();
                self.f.i32_shr_u();
                self.f.i32_const((1i32 << blocks) - 1);
                self.f.i32_and();
                self.push_dsp_dirty();
                self.f.i32_or();
                self.f.select();
                self.f.local_set(store);
            }
            self.f.br(self.f.rel_depth(ready));
            self.f.end();
            self.after_bank(mem2, Some(holder));
        }
        self.f.end();
    }

    /// The shared helpers may have changed which memory is ordinary RAM.
    pub(super) fn close_pointers(&mut self) {
        let Pointers { plan, open, now } = &self.pointers;
        let roots = &plan.roots;
        for (root, open) in roots.iter().zip(open) {
            if let Some((load, store)) = *open
                && root.last > *now
            {
                self.f.i32_const(0);
                self.f.local_set(load);
                if store != load {
                    self.f.i32_const(0);
                    self.f.local_set(store);
                }
            }
        }
    }

    /// Emit the accesses from `start` on that have pointers, with the register arithmetic
    /// between them. Returns how many instructions that covers.
    pub(super) fn play_pointers(
        &mut self,
        cx: &Cx,
        ops: &[Instruction],
        start: usize,
        fp_checked: &mut bool,
        pse_checked: &mut bool,
    ) -> usize {
        let kind = |op: Transfer| {
            (
                matches!(
                    op.kind,
                    TransferKind::Float(_) | TransferKind::Quantized { .. }
                ),
                matches!(op.kind, TransferKind::Quantized { .. }),
            )
        };
        let (mut fp, mut pse) = (*fp_checked, *pse_checked);
        let mut end = start;
        for (index, ins) in ops.iter().enumerate().skip(start) {
            match ins.op {
                Op::Memory(op) if self.pointer_place(start, index).is_some() => {
                    let (float, pair) = kind(op);
                    if index == start {
                        (fp, pse) = (fp || float, pse || pair || float && self.play_requires_pse);
                    } else if float && !fp || pair && !pse {
                        break;
                    }
                    end = index + 1;
                }
                Op::Noop { supervisor: false }
                | Op::Assign(_)
                | Op::Rotate { .. }
                | Op::Compare { .. }
                | Op::CrBit { .. }
                | Op::CrField { .. } => {}
                _ => break,
            }
        }
        if end == start {
            return 0;
        }
        let Op::Memory(first) = ops[start].op else {
            unreachable!("a group starts with an access");
        };
        let (float, pair) = kind(first);
        self.emit_fp_available(cx, start, float, pair, fp_checked, pse_checked);

        // Load what the group reads before the paths split, so the cold arm finds it too.
        let (mut read, mut written) = (0u64, 0u64);
        let (mut stored, mut loaded) = (0u32, 0u32);
        let mut needs: Vec<(usize, bool)> = Vec::new();
        for (index, ins) in ops.iter().enumerate().take(end).skip(start) {
            let (r, w) = int_masks(ins);
            read |= r & !written;
            written |= w;
            let (Op::Memory(op), Some((root, _))) = (&ins.op, self.pointers.plan.at[index]) else {
                continue;
            };
            if kind(*op).0 {
                let bit = 1u32 << op.register;
                if op.store {
                    stored |= bit & !loaded;
                } else {
                    loaded |= bit;
                }
            }
            match needs.iter_mut().find(|need| need.0 == root) {
                Some(need) => need.1 |= op.store,
                None => needs.push((root, op.store)),
            }
        }
        for r in 0..32u8 {
            if self.known[usize::from(r)].is_some() {
                read &= !(1u64 << r);
            }
        }
        self.load_regs(read & !self.regs.valid);
        self.hold_fprs(stored);
        for &(root, _) in &needs {
            self.open_pointer(start, root);
        }
        self.pointers.now = end - 1;
        let before = self.regs;
        let saved_const = self.known;

        let done = self.f.block(BlockType::Empty);
        let slow = self.f.block(BlockType::Empty);
        for (root, store) in needs {
            let start = self.pointer_start(root);
            self.f.local_get(self.pointer((root, start), store).0);
            self.f.i32_eqz();
            self.f.br_if(self.f.rel_depth(slow));
        }
        for (index, ins) in ops.iter().enumerate().take(end).skip(start) {
            let (Op::Memory(op), Some(place)) = (&ins.op, self.pointers.plan.at[index]) else {
                self.emit_pure(&ins.op);
                continue;
            };
            let (pointer, offset) = self.pointer(place, op.store);
            self.transfer_at(*op, pointer, offset);
            self.update_base(*op);
        }
        self.f.br(self.f.rel_depth(done));
        self.f.end();
        self.f.cold();

        let fast = std::mem::replace(&mut self.regs, before);
        self.known = saved_const;
        self.commit();
        self.cold = true;
        for (index, ins) in ops.iter().enumerate().take(end).skip(start) {
            match ins.op {
                Op::Memory(op) if kind(op).1 || op.kind == TransferKind::Multiple => {
                    self.emit_memory(cx, op, index);
                }
                Op::Memory(op) => {
                    let plain = Transfer {
                        update: false,
                        ..op
                    };
                    self.compact_access(cx, plain, index);
                    self.update_base(op);
                }
                _ => self.emit_pure(&ins.op),
            }
        }
        self.cold = false;
        self.regs.proven_single = fast.proven_single;
        self.later_singles = residency::later_singles(&ops[end..]);
        self.meet(fast);
        self.known = [None; 32];
        self.f.end();
        end - start
    }

    fn update_base(&mut self, op: Transfer) {
        if op.update {
            self.push_address(op.address);
            let base = op.address.base.expect("an update has a base");
            self.store_reg_from_stack(Reg::Gpr(base));
        }
    }

    /// Make the access `op` at a host address that is ordinary RAM.
    fn transfer_at(&mut self, op: Transfer, pointer: u32, offset: u32) {
        /// Byte swaps of each 32-bit lane.
        const PAIR: [u8; 16] = [3, 2, 1, 0, 7, 6, 5, 4, 3, 2, 1, 0, 7, 6, 5, 4];
        const SPLAT: [u8; 16] = [3, 2, 1, 0, 3, 2, 1, 0, 3, 2, 1, 0, 3, 2, 1, 0];
        let r = op.register;
        if op.kind == TransferKind::Multiple {
            // In ascending register order, as the helper's are.
            for (index, register) in (r..32).enumerate() {
                let at = offset + 4 * index as u32;
                self.f.local_get(pointer);
                if op.store {
                    self.push_reg(Reg::Gpr(register));
                    self.emit_bswap32_inline();
                    self.f.i32_store(0, at);
                } else {
                    self.f.i32_load(0, at);
                    self.emit_bswap32_inline();
                    self.store_reg_from_stack(Reg::Gpr(register));
                }
            }
            return;
        }
        self.f.local_get(pointer);
        match (op.kind, op.store) {
            (TransferKind::Float(4) | TransferKind::Quantized { single: true, .. }, true) => {
                if let Some(image) = self.fpr_image(r) {
                    self.f.args(&[image, image]);
                    self.f.i8x16_shuffle(SPLAT);
                    self.f.i32x4_extract_lane(0);
                } else if op.kind == TransferKind::Float(4) {
                    self.push_fpr_single_bits(r);
                    self.emit_bswap32_inline();
                } else {
                    self.push_quantized_bits(r, true);
                    self.f.i32_wrap_i64();
                    self.emit_bswap32_inline();
                }
                self.f.i32_store(0, offset);
            }
            (TransferKind::Quantized { .. }, true) => {
                if let Some(image) = self.fpr_image(r) {
                    self.f.args(&[image, image]);
                    self.f.i8x16_shuffle(PAIR);
                    self.f.i64x2_extract_lane(0);
                } else {
                    self.push_quantized_bits(r, false);
                    self.emit_bswap64_inline();
                }
                self.f.i64_store(0, offset);
            }
            (TransferKind::Float(_), true) => {
                self.push_fpr_lane_i64(r, 0);
                self.emit_bswap64_inline();
                self.f.i64_store(0, offset);
            }
            (TransferKind::Float(4) | TransferKind::Quantized { single: true, .. }, false) => {
                self.f.i32_load(0, offset);
                self.f.i32x4_splat();
                self.f.local_tee(self.loc.tmp_v128_a);
                self.f.local_get(self.loc.tmp_v128_a);
                self.f.i8x16_shuffle(SPLAT);
                if op.kind != TransferKind::Float(4) {
                    self.f.i32_const(1f32.to_bits() as i32);
                    self.f.i32x4_replace_lane(1);
                }
                self.store_fpr_image_from_stack(r, false);
                self.regs.proven_single |= 1 << r;
            }
            (TransferKind::Quantized { .. }, false) => {
                self.f.i64_load(0, offset);
                self.f.i64x2_splat();
                self.f.local_tee(self.loc.tmp_v128_a);
                self.f.local_get(self.loc.tmp_v128_a);
                self.f.i8x16_shuffle(PAIR);
                self.store_fpr_image_from_stack(r, false);
                self.regs.proven_single |= 1 << r;
            }
            (TransferKind::Float(_), false) => {
                self.f.i64_load(0, offset);
                self.emit_bswap64_inline();
                self.store_fpr_ps0_i64_from_stack(r);
                self.regs.proven_single &= !(1 << r);
            }
            (kind, true) => {
                self.push_reg(Reg::Gpr(r));
                match kind {
                    TransferKind::Unsigned(1) => self.f.i32_store8(0, offset),
                    TransferKind::Unsigned(2) | TransferKind::SignedHalf => {
                        self.emit_bswap16_inline();
                        self.f.i32_store16(0, offset);
                    }
                    TransferKind::Reverse(2) => self.f.i32_store16(0, offset),
                    TransferKind::Unsigned(_) => {
                        self.emit_bswap32_inline();
                        self.f.i32_store(0, offset);
                    }
                    _ => self.f.i32_store(0, offset),
                }
            }
            (kind, false) => {
                match kind {
                    TransferKind::Unsigned(1) => self.f.i32_load8_u(0, offset),
                    TransferKind::Unsigned(2) | TransferKind::SignedHalf => {
                        self.f.i32_load16_u(0, offset);
                        self.emit_bswap16_inline();
                        if kind == TransferKind::SignedHalf {
                            self.f.i32_extend16_s();
                        }
                    }
                    TransferKind::Reverse(2) => self.f.i32_load16_u(0, offset),
                    TransferKind::Unsigned(_) => {
                        self.f.i32_load(0, offset);
                        self.emit_bswap32_inline();
                    }
                    _ => self.f.i32_load(0, offset),
                }
                self.store_reg_from_stack(Reg::Gpr(r));
            }
        }
    }
}
