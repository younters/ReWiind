//! Loads and stores in place outside MEM1: MEM2, the locked cache and the graphics gather
//! buffer. The code is the same for every block, so there is one copy of it for each width,
//! next to the entry trampoline, and an access that is not in MEM1 only jumps there.
//!
//! A routine gets the address in `T4`, the bytes to store in `T5` in memory order, and in `X16`
//! where to return: there if it did the access, four bytes on if it did not and changed
//! nothing. A load comes back with the place of its bytes in host memory in `T6`, as a 64-bit
//! offset from the start of MEM1.

use super::*;

/// Where the routines start in the code of [`emit_trampoline`], by the logarithm of the width.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Elsewhere {
    pub(crate) loads: [usize; 4],
    pub(crate) stores: [usize; 4],
}

impl Elsewhere {
    /// The same for code that lies at `start`.
    pub(crate) fn at(self, start: usize) -> Self {
        Self {
            loads: self.loads.map(|at| start + at),
            stores: self.stores.map(|at| start + at),
        }
    }
}

pub(super) fn emit(a: &mut Assembler, lay: &region_abi::Layout) -> Elsewhere {
    let mut routines = Elsewhere::default();
    for log in 0..4 {
        let width = 1 << log;
        routines.loads[log] = a.pos() * 4;
        emit_load(a, lay, width);
        routines.stores[log] = a.pos() * 4;
        emit_store(a, lay, width);
    }
    routines
}

fn emit_load(a: &mut Assembler, lay: &region_abi::Layout, width: u8) {
    let (other, read, miss) = (a.label(), a.label(), a.label());
    emit_mem2_offset(a, lay, width, lay.checked_read2.trailing_zeros(), other);
    // As `emit_copy_check`: bit 2 stands only while no copy is pending.
    a.tbnz(MASK_REG, 2, read);
    a.mov_imm32(T8, lay.mem1_copy_lines << lay.copy_line_shift);
    a.add32(T8, T8, T6);
    a.lsr32_imm(T8, T8, lay.copy_line_shift);
    a.load_u64_offset(T7, M_REG, lay.copy_lines, T7);
    a.ldrh_reg(T7, T7, T8);
    a.cbnz32(T7, miss);
    a.bind(read);
    a.load_u64_offset(T7, M_REG, lay.mem2, T8);
    a.add64(T6, T6, T7);
    a.sub64(T6, T6, MEM1_REG);
    a.br(X16);
    a.bind(other);
    #[cfg(feature = "play-layout")]
    {
        emit_locked_place(a, width, miss);
        a.sub64(T6, T6, MEM1_REG);
        a.br(X16);
    }
    emit_miss(a, miss);
}

fn emit_store(a: &mut Assembler, lay: &region_abi::Layout, width: u8) {
    let (other, miss) = (a.label(), a.label());
    #[cfg(feature = "play-layout")]
    {
        let next = a.label();
        emit_port_append(a, width, next, miss);
        a.bind(next);
    }
    emit_mem2_offset(a, lay, width, 3, other);
    // The helper tells a DSP worker, and those who watch the block.
    a.cbnz64(DSP_REG, miss);
    a.load_u64_offset(T7, M_REG, lay.watched2, T7);
    a.lsr32_imm(T8, T6, 8);
    a.ldrh_reg(T7, T7, T8);
    emit_watched_test(a, width, miss);
    a.load_u64_offset(T7, M_REG, lay.mem2, T7);
    emit_store_bytes(a, T5, width, T7, T6);
    a.br(X16);
    a.bind(other);
    #[cfg(feature = "play-layout")]
    {
        emit_locked_place(a, width, miss);
        emit_store_bytes(a, T5, width, T6, ZR);
        a.br(X16);
    }
    emit_miss(a, miss);
}

fn emit_miss(a: &mut Assembler, miss: Label) {
    a.bind(miss);
    a.add64_imm(X16, X16, 4);
    a.br(X16);
}

/// Put the MEM2 offset of the access into `T6`, or go to `other`. `mapped` is the bit of the
/// mask that allows the access; it is never set on a console without MEM2.
fn emit_mem2_offset(
    a: &mut Assembler,
    lay: &region_abi::Layout,
    width: u8,
    mapped: u32,
    other: Label,
) {
    a.tbz(MASK_REG, mapped, other);
    a.and32_imm(T6, T4, 0xbfff_ffff);
    a.mov_imm32(T7, 0x9000_0000);
    a.sub32(T6, T6, T7);
    a.mov_imm32(T7, lay.mem2_fast_len - u32::from(width));
    a.cmp32(T6, T7);
    a.b_cond(Cond::Hi, other);
}

/// Put the host address of an access to the locked cache into `T6`, or go to `miss` if it is
/// elsewhere or code may not go there now (`arm_locked_cache`).
#[cfg(feature = "play-layout")]
fn emit_locked_place(a: &mut Assembler, width: u8, miss: Label) {
    a.mov_imm32(T6, 0xe000_0000);
    a.sub32(T6, T4, T6);
    a.mov_imm32(T7, 0x4000 - u32::from(width));
    a.cmp32(T6, T7);
    a.b_cond(Cond::Hi, miss);
    let armed = region_abi::play_layout().locked_stores;
    a.load_u64_offset(T7, M_REG, armed, T8);
    a.cbz64(T7, miss);
    a.add64(T6, T6, T7);
}

/// Append the store to the graphics gather buffer, or go to `other` if the address is not the
/// port's, or to `miss` if the runtime does not allow it now (`PlayState::gather`) or the store
/// completes a block.
#[cfg(feature = "play-layout")]
fn emit_port_append(a: &mut Assembler, width: u8, other: Label, miss: Label) {
    let play = region_abi::play_layout();
    a.mov_imm32(T6, 0xcc00_8000);
    a.sub32(T6, T4, T6);
    a.cmp32_imm(T6, 32 - u32::from(width));
    a.b_cond(Cond::Hi, other);
    a.load_u64_offset(T6, M_REG, play.gather, T7);
    a.cbz64(T6, miss);
    a.add64(T6, M_REG, T6);
    a.ldrb_uoff(T7, T6, play.gather_len);
    a.add32_imm(T8, T7, u32::from(width));
    a.cmp32_imm(T8, 32);
    a.b_cond(Cond::Cs, miss);
    a.strb_uoff(T8, T6, play.gather_len);
    emit_store_bytes(a, T5, width, T6, T7);
    a.load_u64_offset(T6, M_REG, play.gather_bytes, T7);
    a.ldr64_reg(T7, M_REG, T6);
    a.add64_imm(T7, T7, u32::from(width));
    a.str64_reg(T7, M_REG, T6);
    a.br(X16);
}

impl Lowerer {
    /// Try the access at `T4` outside MEM1, a store with its bytes in `T5`: go to `done` if
    /// that did it, else on to the next instruction. Changes `T6..=T8` and `X16`.
    pub(super) fn emit_elsewhere(&mut self, width: u8, store: bool, done: Label) {
        let log = width.trailing_zeros() as usize;
        let routine = if store {
            self.elsewhere.stores[log]
        } else {
            self.elsewhere.loads[log]
        };
        self.a.mov_imm64(T8, routine as u64);
        self.a.adr_after_next(X16);
        self.a.br(T8);
        self.a.b(done);
    }
}
