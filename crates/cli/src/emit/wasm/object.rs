//! Zero-dependency WebAssembly binary and relocatable object file (linking v2) encoder
//! (spec 05g §1, §3).
//!
//! Produces standard `.o` object files that `rust-lld` (`wasm-ld`) links directly with
//! `alchemii-runtime` and the generated game crate without invoking `clang`.

use std::collections::HashMap;

/// WebAssembly value types used by emitted code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(super) enum ValType {
    I32 = 0x7f,
    I64 = 0x7e,
    F64 = 0x7c,
    V128 = 0x7b,
}

/// WebAssembly block result type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum BlockType {
    Empty = 0x40,
    I32 = 0x7f,
    I64 = 0x7e,
    V128 = 0x7b,
}

/// A WebAssembly function signature.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct FuncType {
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

/// Symbol table index inside an object file's `WASM_SYMBOL_TABLE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct SymIdx(pub u32);

/// Relocation entry kinds (WebAssembly Tool Conventions linking v2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum RelocKind {
    FunctionIndexLeb = 0,
    TableIndexSleb = 1,
    TableIndexI32 = 2,
    MemoryAddrSleb = 4,
    TypeIndexLeb = 6,
    GlobalIndexLeb = 7,
    TableNumberLeb = 20,
}

impl RelocKind {
    const fn has_addend(self) -> bool {
        matches!(self, Self::MemoryAddrSleb)
    }
}

#[derive(Clone, Copy, Debug)]
struct Reloc {
    kind: RelocKind,
    offset: u32,
    /// Symbol table index for symbol-based relocations, or type section index for `TypeIndexLeb`.
    index: u32,
    addend: i32,
}

/// Structured WebAssembly function body builder with relocation recording.
pub(super) struct FuncBody {
    param_count: u32,
    locals: Vec<ValType>,
    code: Vec<u8>,
    relocs: Vec<Reloc>,
    depth: u32,
}

impl FuncBody {
    pub(super) fn new(param_count: u32) -> Self {
        Self {
            param_count,
            locals: Vec::new(),
            code: Vec::new(),
            relocs: Vec::new(),
            depth: 0,
        }
    }

    /// Allocate a new local variable and return its Wasm local index.
    pub(super) fn alloc_local(&mut self, ty: ValType) -> u32 {
        let idx = self.param_count + self.locals.len() as u32;
        self.locals.push(ty);
        idx
    }

    /// Relative branch depth from the current nesting level to a target block opened at `target_depth`
    /// (where `target_depth` is the depth *after* opening that block).
    pub(super) fn rel_depth(&self, target_depth: u32) -> u32 {
        self.depth
            .checked_sub(target_depth)
            .expect("target control depth must enclose current depth")
    }

    #[inline]
    fn byte(&mut self, b: u8) {
        self.code.push(b);
    }

    pub(super) fn block(&mut self, ty: BlockType) -> u32 {
        self.byte(0x02);
        self.byte(ty as u8);
        self.depth += 1;
        self.depth
    }

    pub(super) fn loop_(&mut self, ty: BlockType) -> u32 {
        self.byte(0x03);
        self.byte(ty as u8);
        self.depth += 1;
        self.depth
    }

    pub(super) fn if_(&mut self, ty: BlockType) -> u32 {
        self.byte(0x04);
        self.byte(ty as u8);
        self.depth += 1;
        self.depth
    }

    pub(super) fn else_(&mut self) {
        self.byte(0x05);
    }

    pub(super) fn end(&mut self) {
        self.byte(0x0b);
        self.depth = self
            .depth
            .checked_sub(1)
            .expect("matched structured control end");
    }

    /// Mark what follows as rarely reached (see `branch_hints`). A `nop` costs nothing.
    pub(super) fn cold(&mut self) {
        self.byte(0x01);
    }

    /// Like `br_if`, for a branch that is rarely taken to a place that is not itself cold.
    pub(super) fn br_if_rare(&mut self, rel: u32) {
        self.byte(0x01);
        self.br_if(rel);
    }

    pub(super) fn br(&mut self, rel: u32) {
        self.byte(0x0c);
        write_uleb128(&mut self.code, rel);
    }

    pub(super) fn br_if(&mut self, rel: u32) {
        self.byte(0x0d);
        write_uleb128(&mut self.code, rel);
    }

    pub(super) fn br_table(&mut self, targets: &[u32], default: u32) {
        self.byte(0x0e);
        write_uleb128(&mut self.code, targets.len() as u32);
        for &target in targets {
            write_uleb128(&mut self.code, target);
        }
        write_uleb128(&mut self.code, default);
    }

    pub(super) fn call(&mut self, sym: SymIdx, func_index: u32) {
        self.byte(0x10);
        let offset = self.code.len() as u32;
        write_uleb128_5(&mut self.code, func_index);
        self.relocs.push(Reloc {
            kind: RelocKind::FunctionIndexLeb,
            offset,
            index: sym.0,
            addend: 0,
        });
    }

    pub(super) fn return_call(&mut self, sym: SymIdx, func_index: u32) {
        self.byte(0x12);
        let offset = self.code.len() as u32;
        write_uleb128_5(&mut self.code, func_index);
        self.relocs.push(Reloc {
            kind: RelocKind::FunctionIndexLeb,
            offset,
            index: sym.0,
            addend: 0,
        });
    }

    pub(super) fn call_indirect(&mut self, type_idx: u32, table_sym: SymIdx) {
        self.byte(0x11);
        let type_offset = self.code.len() as u32;
        write_uleb128_5(&mut self.code, type_idx);
        self.relocs.push(Reloc {
            kind: RelocKind::TypeIndexLeb,
            offset: type_offset,
            index: type_idx,
            addend: 0,
        });
        let table_offset = self.code.len() as u32;
        write_uleb128_5(&mut self.code, 0);
        self.relocs.push(Reloc {
            kind: RelocKind::TableNumberLeb,
            offset: table_offset,
            index: table_sym.0,
            addend: 0,
        });
    }

    pub(super) fn return_call_indirect(&mut self, type_idx: u32, table_sym: SymIdx) {
        self.byte(0x13);
        let type_offset = self.code.len() as u32;
        write_uleb128_5(&mut self.code, type_idx);
        self.relocs.push(Reloc {
            kind: RelocKind::TypeIndexLeb,
            offset: type_offset,
            index: type_idx,
            addend: 0,
        });
        let table_offset = self.code.len() as u32;
        write_uleb128_5(&mut self.code, 0);
        self.relocs.push(Reloc {
            kind: RelocKind::TableNumberLeb,
            offset: table_offset,
            index: table_sym.0,
            addend: 0,
        });
    }

    pub(super) fn return_(&mut self) {
        self.byte(0x0f);
    }

    pub(super) fn unreachable(&mut self) {
        self.byte(0x00);
    }

    pub(super) fn drop_(&mut self) {
        self.byte(0x1a);
    }

    pub(super) fn select(&mut self) {
        self.byte(0x1b);
    }

    pub(super) fn local_get(&mut self, idx: u32) {
        self.byte(0x20);
        write_uleb128(&mut self.code, idx);
    }

    pub(super) fn local_set(&mut self, idx: u32) {
        self.byte(0x21);
        write_uleb128(&mut self.code, idx);
    }

    pub(super) fn local_tee(&mut self, idx: u32) {
        self.byte(0x22);
        write_uleb128(&mut self.code, idx);
    }

    pub(super) fn global_get(&mut self, sym: SymIdx, global_index: u32) {
        self.byte(0x23);
        let offset = self.code.len() as u32;
        write_uleb128_5(&mut self.code, global_index);
        self.relocs.push(Reloc {
            kind: RelocKind::GlobalIndexLeb,
            offset,
            index: sym.0,
            addend: 0,
        });
    }

    pub(super) fn global_set(&mut self, sym: SymIdx, global_index: u32) {
        self.byte(0x24);
        let offset = self.code.len() as u32;
        write_uleb128_5(&mut self.code, global_index);
        self.relocs.push(Reloc {
            kind: RelocKind::GlobalIndexLeb,
            offset,
            index: sym.0,
            addend: 0,
        });
    }

    fn memop(&mut self, opcode: u8, align: u32, offset: u32) {
        self.byte(opcode);
        write_uleb128(&mut self.code, align);
        write_uleb128(&mut self.code, offset);
    }

    pub(super) fn i32_load(&mut self, align: u32, offset: u32) {
        self.memop(0x28, align, offset);
    }

    pub(super) fn i64_load(&mut self, align: u32, offset: u32) {
        self.memop(0x29, align, offset);
    }

    pub(super) fn i32_load8_u(&mut self, align: u32, offset: u32) {
        self.memop(0x2d, align, offset);
    }

    pub(super) fn i32_load16_u(&mut self, align: u32, offset: u32) {
        self.memop(0x2f, align, offset);
    }

    pub(super) fn i32_store(&mut self, align: u32, offset: u32) {
        self.memop(0x36, align, offset);
    }

    pub(super) fn i64_store(&mut self, align: u32, offset: u32) {
        self.memop(0x37, align, offset);
    }

    pub(super) fn i32_store8(&mut self, align: u32, offset: u32) {
        self.memop(0x3a, align, offset);
    }

    pub(super) fn i32_store16(&mut self, align: u32, offset: u32) {
        self.memop(0x3b, align, offset);
    }

    pub(super) fn i32_const(&mut self, value: i32) {
        self.byte(0x41);
        write_sleb128_i32(&mut self.code, value);
    }

    pub(super) fn i32_const_memory_addr(&mut self, sym: SymIdx, addend: i32) {
        self.byte(0x41);
        let offset = self.code.len() as u32;
        write_sleb128_5(&mut self.code, addend);
        self.relocs.push(Reloc {
            kind: RelocKind::MemoryAddrSleb,
            offset,
            index: sym.0,
            addend,
        });
    }

    pub(super) fn i32_const_table_index(&mut self, sym: SymIdx) {
        self.byte(0x41);
        let offset = self.code.len() as u32;
        write_sleb128_5(&mut self.code, 0);
        self.relocs.push(Reloc {
            kind: RelocKind::TableIndexSleb,
            offset,
            index: sym.0,
            addend: 0,
        });
    }

    pub(super) fn i64_const(&mut self, value: i64) {
        self.byte(0x42);
        write_sleb128_i64(&mut self.code, value);
    }

    pub(super) fn f64_const(&mut self, value: f64) {
        self.byte(0x44);
        self.code.extend_from_slice(&value.to_le_bytes());
    }

    pub(super) fn i32_eqz(&mut self) {
        self.byte(0x45);
    }
    pub(super) fn i32_eq(&mut self) {
        self.byte(0x46);
    }
    pub(super) fn i32_ne(&mut self) {
        self.byte(0x47);
    }
    pub(super) fn i32_lt_s(&mut self) {
        self.byte(0x48);
    }
    pub(super) fn i32_lt_u(&mut self) {
        self.byte(0x49);
    }
    pub(super) fn i32_gt_s(&mut self) {
        self.byte(0x4a);
    }
    pub(super) fn i32_gt_u(&mut self) {
        self.byte(0x4b);
    }
    pub(super) fn i32_le_s(&mut self) {
        self.byte(0x4c);
    }
    pub(super) fn i32_le_u(&mut self) {
        self.byte(0x4d);
    }
    pub(super) fn i32_ge_s(&mut self) {
        self.byte(0x4e);
    }
    pub(super) fn i32_ge_u(&mut self) {
        self.byte(0x4f);
    }

    pub(super) fn i64_eqz(&mut self) {
        self.byte(0x50);
    }
    pub(super) fn i64_eq(&mut self) {
        self.byte(0x51);
    }
    pub(super) fn i64_ne(&mut self) {
        self.byte(0x52);
    }
    pub(super) fn i64_lt_s(&mut self) {
        self.byte(0x53);
    }
    pub(super) fn i64_lt_u(&mut self) {
        self.byte(0x54);
    }
    pub(super) fn i64_gt_u(&mut self) {
        self.byte(0x56);
    }
    pub(super) fn i64_le_u(&mut self) {
        self.byte(0x58);
    }
    pub(super) fn i64_ge_u(&mut self) {
        self.byte(0x5a);
    }

    pub(super) fn f64_eq(&mut self) {
        self.byte(0x61);
    }
    pub(super) fn f64_lt(&mut self) {
        self.byte(0x63);
    }
    pub(super) fn f64_gt(&mut self) {
        self.byte(0x64);
    }
    pub(super) fn f64_ge(&mut self) {
        self.byte(0x66);
    }

    pub(super) fn i32_clz(&mut self) {
        self.byte(0x67);
    }
    pub(super) fn i32_ctz(&mut self) {
        self.byte(0x68);
    }
    pub(super) fn i32_add(&mut self) {
        self.byte(0x6a);
    }
    pub(super) fn i32_sub(&mut self) {
        self.byte(0x6b);
    }
    pub(super) fn i32_mul(&mut self) {
        self.byte(0x6c);
    }
    pub(super) fn i32_div_s(&mut self) {
        self.byte(0x6d);
    }
    pub(super) fn i32_div_u(&mut self) {
        self.byte(0x6e);
    }
    pub(super) fn i32_and(&mut self) {
        self.byte(0x71);
    }
    pub(super) fn i32_or(&mut self) {
        self.byte(0x72);
    }
    pub(super) fn i32_xor(&mut self) {
        self.byte(0x73);
    }
    pub(super) fn i32_shl(&mut self) {
        self.byte(0x74);
    }
    pub(super) fn i32_shr_s(&mut self) {
        self.byte(0x75);
    }
    pub(super) fn i32_shr_u(&mut self) {
        self.byte(0x76);
    }
    pub(super) fn i32_rotl(&mut self) {
        self.byte(0x77);
    }
    pub(super) fn i32_rotr(&mut self) {
        self.byte(0x78);
    }

    pub(super) fn i64_add(&mut self) {
        self.byte(0x7c);
    }
    pub(super) fn i64_sub(&mut self) {
        self.byte(0x7d);
    }
    pub(super) fn i64_mul(&mut self) {
        self.byte(0x7e);
    }
    pub(super) fn i64_div_u(&mut self) {
        self.byte(0x80);
    }
    pub(super) fn i64_and(&mut self) {
        self.byte(0x83);
    }
    pub(super) fn i64_or(&mut self) {
        self.byte(0x84);
    }
    pub(super) fn i64_xor(&mut self) {
        self.byte(0x85);
    }
    pub(super) fn i64_rotl(&mut self) {
        self.byte(0x89);
    }

    pub(super) fn i64_shl(&mut self) {
        self.byte(0x86);
    }
    pub(super) fn i64_shr_s(&mut self) {
        self.byte(0x87);
    }
    pub(super) fn i64_shr_u(&mut self) {
        self.byte(0x88);
    }

    pub(super) fn f32_add(&mut self) {
        self.byte(0x92);
    }
    pub(super) fn f32_sub(&mut self) {
        self.byte(0x93);
    }
    pub(super) fn f32_mul(&mut self) {
        self.byte(0x94);
    }
    pub(super) fn f32_div(&mut self) {
        self.byte(0x95);
    }

    pub(super) fn f64_add(&mut self) {
        self.byte(0xa0);
    }
    pub(super) fn f64_sub(&mut self) {
        self.byte(0xa1);
    }
    pub(super) fn f64_mul(&mut self) {
        self.byte(0xa2);
    }
    pub(super) fn f64_div(&mut self) {
        self.byte(0xa3);
    }
    pub(super) fn f64_sqrt(&mut self) {
        self.byte(0x9f);
    }

    pub(super) fn i32_wrap_i64(&mut self) {
        self.byte(0xa7);
    }
    pub(super) fn i32_trunc_f64_s(&mut self) {
        self.byte(0xaa);
    }
    pub(super) fn i64_extend_i32_s(&mut self) {
        self.byte(0xac);
    }
    pub(super) fn i64_extend_i32_u(&mut self) {
        self.byte(0xad);
    }
    pub(super) fn f32_demote_f64(&mut self) {
        self.byte(0xb6);
    }
    pub(super) fn f64_promote_f32(&mut self) {
        self.byte(0xbb);
    }
    pub(super) fn i32_reinterpret_f32(&mut self) {
        self.byte(0xbc);
    }
    pub(super) fn i64_reinterpret_f64(&mut self) {
        self.byte(0xbd);
    }
    pub(super) fn f32_reinterpret_i32(&mut self) {
        self.byte(0xbe);
    }
    pub(super) fn f64_reinterpret_i64(&mut self) {
        self.byte(0xbf);
    }
    pub(super) fn i32_extend8_s(&mut self) {
        self.byte(0xc0);
    }
    pub(super) fn i32_extend16_s(&mut self) {
        self.byte(0xc1);
    }

    // --- Wasm SIMD128 (`0xfd` prefix) ---

    fn simd_op(&mut self, op: u32) {
        self.byte(0xfd);
        write_uleb128(&mut self.code, op);
    }

    pub(super) fn v128_load(&mut self, align: u32, offset: u32) {
        self.simd_op(0x00);
        write_uleb128(&mut self.code, align);
        write_uleb128(&mut self.code, offset);
    }

    pub(super) fn v128_store(&mut self, align: u32, offset: u32) {
        self.simd_op(0x0b);
        write_uleb128(&mut self.code, align);
        write_uleb128(&mut self.code, offset);
    }

    /// Load 64 bits into both halves of a `v128`.
    pub(super) fn v128_load64_splat(&mut self, align: u32, offset: u32) {
        self.simd_op(0x0a);
        write_uleb128(&mut self.code, align);
        write_uleb128(&mut self.code, offset);
    }

    /// Store 64-bit lane `lane` of a `v128`.
    pub(super) fn v128_store64_lane(&mut self, align: u32, offset: u32, lane: u8) {
        self.simd_op(0x5b);
        write_uleb128(&mut self.code, align);
        write_uleb128(&mut self.code, offset);
        self.byte(lane);
    }

    pub(super) fn v128_const(&mut self, bytes: [u8; 16]) {
        self.simd_op(0x0c);
        self.code.extend_from_slice(&bytes);
    }

    pub(super) fn i8x16_shuffle(&mut self, lanes: [u8; 16]) {
        self.simd_op(0x0d);
        self.code.extend_from_slice(&lanes);
    }

    pub(super) fn i32x4_splat(&mut self) {
        self.simd_op(0x11);
    }

    pub(super) fn i32x4_extract_lane(&mut self, lane: u8) {
        self.simd_op(0x1b);
        self.byte(lane);
    }

    pub(super) fn i32x4_replace_lane(&mut self, lane: u8) {
        self.simd_op(0x1c);
        self.byte(lane);
    }

    pub(super) fn f32x4_extract_lane(&mut self, lane: u8) {
        self.simd_op(0x1f);
        self.byte(lane);
    }

    pub(super) fn f32x4_replace_lane(&mut self, lane: u8) {
        self.simd_op(0x20);
        self.byte(lane);
    }

    pub(super) fn v128_bitselect(&mut self) {
        self.simd_op(0x52);
    }

    pub(super) fn i64x2_extend_low_i32x4_s(&mut self) {
        self.simd_op(0xc7);
    }

    pub(super) fn i64x2_extend_low_i32x4_u(&mut self) {
        self.simd_op(0xc9);
    }

    pub(super) fn i64x2_shr_u(&mut self) {
        self.simd_op(0xcd);
    }

    pub(super) fn i64x2_splat(&mut self) {
        self.simd_op(0x12);
    }

    pub(super) fn f32x4_splat(&mut self) {
        self.simd_op(0x13);
    }

    pub(super) fn f64x2_splat(&mut self) {
        self.simd_op(0x14);
    }

    pub(super) fn i64x2_extract_lane(&mut self, lane: u8) {
        self.simd_op(0x1d);
        self.byte(lane);
    }

    pub(super) fn i64x2_replace_lane(&mut self, lane: u8) {
        self.simd_op(0x1e);
        self.byte(lane);
    }

    pub(super) fn f64x2_extract_lane(&mut self, lane: u8) {
        self.simd_op(0x21);
        self.byte(lane);
    }

    pub(super) fn f32x4_eq(&mut self) {
        self.simd_op(0x41);
    }

    pub(super) fn i32x4_all_true(&mut self) {
        self.simd_op(0xa3);
    }

    pub(super) fn f32x4_ne(&mut self) {
        self.simd_op(0x42);
    }

    pub(super) fn f64x2_eq(&mut self) {
        self.simd_op(0x47);
    }

    pub(super) fn f64x2_ne(&mut self) {
        self.simd_op(0x48);
    }

    pub(super) fn v128_and(&mut self) {
        self.simd_op(0x4e);
    }

    pub(super) fn v128_or(&mut self) {
        self.simd_op(0x50);
    }

    pub(super) fn v128_xor(&mut self) {
        self.simd_op(0x51);
    }

    pub(super) fn v128_any_true(&mut self) {
        self.simd_op(0x53);
    }

    pub(super) fn i32x4_lt_u(&mut self) {
        self.simd_op(0x3a);
    }

    pub(super) fn f64x2_promote_low_f32x4(&mut self) {
        self.simd_op(0x5f);
    }

    pub(super) fn f32x4_demote_f64x2_zero(&mut self) {
        self.simd_op(0x5e);
    }

    pub(super) fn i64x2_all_true(&mut self) {
        self.simd_op(0xc3);
    }

    pub(super) fn i64x2_shl(&mut self) {
        self.simd_op(0xcb);
    }

    pub(super) fn i64x2_sub(&mut self) {
        self.simd_op(0xd1);
    }

    pub(super) fn i64x2_eq(&mut self) {
        self.simd_op(0xd6);
    }

    pub(super) fn f32x4_abs(&mut self) {
        self.simd_op(0xe0);
    }

    pub(super) fn f32x4_neg(&mut self) {
        self.simd_op(0xe1);
    }

    pub(super) fn f32x4_add(&mut self) {
        self.simd_op(0xe4);
    }

    pub(super) fn f32x4_sub(&mut self) {
        self.simd_op(0xe5);
    }

    pub(super) fn f32x4_mul(&mut self) {
        self.simd_op(0xe6);
    }

    pub(super) fn f32x4_div(&mut self) {
        self.simd_op(0xe7);
    }

    pub(super) fn f64x2_neg(&mut self) {
        self.simd_op(0xed);
    }

    pub(super) fn f64x2_add(&mut self) {
        self.simd_op(0xf0);
    }

    pub(super) fn f64x2_sub(&mut self) {
        self.simd_op(0xf1);
    }

    pub(super) fn f64x2_mul(&mut self) {
        self.simd_op(0xf2);
    }

    pub(super) fn f64x2_div(&mut self) {
        self.simd_op(0xf3);
    }

    fn encode_locals(&self) -> Vec<u8> {
        let mut runs: Vec<(u32, ValType)> = Vec::new();
        for &ty in &self.locals {
            if let Some(last) = runs.last_mut()
                && last.1 == ty
            {
                last.0 += 1;
            } else {
                runs.push((1, ty));
            }
        }
        let mut out = Vec::new();
        write_uleb128(&mut out, runs.len() as u32);
        for (count, ty) in runs {
            write_uleb128(&mut out, count);
            out.push(ty as u8);
        }
        out
    }
}

struct FuncImport {
    name: String,
    type_idx: u32,
    sym: SymIdx,
    func_idx: u32,
}

struct DefinedFunc {
    type_idx: u32,
    body: Option<FuncBody>,
}

struct DataSegment {
    name: String,
    align_log2: u32,
    data: Vec<u8>,
    relocs: Vec<Reloc>,
}

enum Symbol {
    Function {
        flags: u32,
        func_idx: u32,
        name: Option<String>,
    },
    Data {
        flags: u32,
        name: String,
        segment: u32,
        offset: u32,
        size: u32,
    },
    Global {
        flags: u32,
        global_idx: u32,
    },
    Table {
        flags: u32,
        table_idx: u32,
    },
}

const WASM_SYM_BINDING_LOCAL: u32 = 0x02;
const WASM_SYM_VISIBILITY_HIDDEN: u32 = 0x04;
const WASM_SYM_UNDEFINED: u32 = 0x10;

/// Builder for a single relocatable WebAssembly `.o` object file (linking v2).
pub(super) struct ObjectBuilder {
    types: Vec<FuncType>,
    type_map: HashMap<FuncType, u32>,
    func_imports: Vec<FuncImport>,
    func_import_map: HashMap<String, usize>,
    defined_funcs: Vec<DefinedFunc>,
    data_segments: Vec<DataSegment>,
    symbols: Vec<Symbol>,
    stack_pointer: Option<(SymIdx, u32)>,
    indirect_table: Option<SymIdx>,
}

impl ObjectBuilder {
    pub(super) fn new() -> Self {
        Self {
            types: Vec::new(),
            type_map: HashMap::new(),
            func_imports: Vec::new(),
            func_import_map: HashMap::new(),
            defined_funcs: Vec::new(),
            data_segments: Vec::new(),
            symbols: Vec::new(),
            stack_pointer: None,
            indirect_table: None,
        }
    }

    /// Return the symbol index for `env.__indirect_function_table` (table 0), needed for
    /// `call_indirect` `R_WASM_TABLE_NUMBER_LEB` relocations.
    pub(super) fn indirect_table_sym(&mut self) -> SymIdx {
        if let Some(sym) = self.indirect_table {
            return sym;
        }
        let sym = SymIdx(self.symbols.len() as u32);
        self.symbols.push(Symbol::Table {
            flags: WASM_SYM_UNDEFINED,
            table_idx: 0,
        });
        self.indirect_table = Some(sym);
        sym
    }

    pub(super) fn intern_type(&mut self, params: &[ValType], results: &[ValType]) -> u32 {
        let ty = FuncType {
            params: params.to_vec(),
            results: results.to_vec(),
        };
        if let Some(&idx) = self.type_map.get(&ty) {
            return idx;
        }
        let idx = self.types.len() as u32;
        self.types.push(ty.clone());
        self.type_map.insert(ty, idx);
        idx
    }

    /// Import `env.__stack_pointer` (mutable i32) on first use and return `(sym, global_idx)`.
    pub(super) fn stack_pointer(&mut self) -> (SymIdx, u32) {
        if let Some(sp) = self.stack_pointer {
            return sp;
        }
        let sym = SymIdx(self.symbols.len() as u32);
        self.symbols.push(Symbol::Global {
            flags: WASM_SYM_UNDEFINED,
            global_idx: 0,
        });
        let pair = (sym, 0);
        self.stack_pointer = Some(pair);
        pair
    }

    /// Declare an imported external `env` function. Must be called before defining functions so
    /// function indices stay contiguous (imports precede defined functions in Wasm).
    pub(super) fn import_func(
        &mut self,
        name: &str,
        params: &[ValType],
        results: &[ValType],
    ) -> (SymIdx, u32) {
        if let Some(&existing) = self.func_import_map.get(name) {
            let imp = &self.func_imports[existing];
            return (imp.sym, imp.func_idx);
        }
        assert!(
            self.defined_funcs.is_empty(),
            "all imported functions must be declared before defined functions"
        );
        let type_idx = self.intern_type(params, results);
        let func_idx = self.func_imports.len() as u32;
        let sym = SymIdx(self.symbols.len() as u32);
        self.symbols.push(Symbol::Function {
            flags: WASM_SYM_UNDEFINED,
            func_idx,
            name: None,
        });
        let pos = self.func_imports.len();
        self.func_imports.push(FuncImport {
            name: name.to_owned(),
            type_idx,
            sym,
            func_idx,
        });
        self.func_import_map.insert(name.to_owned(), pos);
        (sym, func_idx)
    }

    /// Reserve a defined internal (`local`) function slot.
    pub(super) fn declare_defined_func(
        &mut self,
        name: &str,
        params: &[ValType],
        results: &[ValType],
    ) -> (usize, SymIdx, u32) {
        self.declare_defined_func_flags(name, params, results, WASM_SYM_BINDING_LOCAL)
    }

    /// Reserve a defined hidden-global function slot (linkable across shard `.o` files).
    pub(super) fn declare_defined_func_hidden(
        &mut self,
        name: &str,
        params: &[ValType],
        results: &[ValType],
    ) -> (usize, SymIdx, u32) {
        self.declare_defined_func_flags(name, params, results, WASM_SYM_VISIBILITY_HIDDEN)
    }

    fn declare_defined_func_flags(
        &mut self,
        name: &str,
        params: &[ValType],
        results: &[ValType],
        flags: u32,
    ) -> (usize, SymIdx, u32) {
        let type_idx = self.intern_type(params, results);
        let slot = self.defined_funcs.len();
        let func_idx = (self.func_imports.len() + slot) as u32;
        let sym = SymIdx(self.symbols.len() as u32);
        self.symbols.push(Symbol::Function {
            flags,
            func_idx,
            name: Some(name.to_owned()),
        });
        self.defined_funcs.push(DefinedFunc {
            type_idx,
            body: None,
        });
        (slot, sym, func_idx)
    }

    /// Attach the finished body to a reserved defined function slot.
    pub(super) fn define_func_body(&mut self, slot: usize, body: FuncBody) {
        assert_eq!(
            body.depth, 0,
            "unclosed structured control block in function"
        );
        self.defined_funcs[slot].body = Some(body);
    }

    /// Add a read-only data segment and a symbol referencing its full contents.
    pub(super) fn add_data_segment(
        &mut self,
        segment_name: &str,
        symbol_name: &str,
        align_log2: u32,
        global: bool,
        data: Vec<u8>,
        table_relocs: &[(u32, SymIdx)],
    ) -> SymIdx {
        let seg_idx = self.data_segments.len() as u32;
        let size = data.len() as u32;
        let relocs = table_relocs
            .iter()
            .map(|&(offset, symbol)| Reloc {
                kind: RelocKind::TableIndexI32,
                offset,
                index: symbol.0,
                addend: 0,
            })
            .collect();
        self.data_segments.push(DataSegment {
            name: segment_name.to_owned(),
            align_log2,
            data,
            relocs,
        });
        let sym = SymIdx(self.symbols.len() as u32);
        self.symbols.push(Symbol::Data {
            flags: if global { 0 } else { WASM_SYM_BINDING_LOCAL },
            name: symbol_name.to_owned(),
            segment: seg_idx,
            offset: 0,
            size,
        });
        sym
    }

    /// Encode the complete relocatable WebAssembly `.o` object file.
    pub(super) fn finish(self) -> Vec<u8> {
        let mut out = Vec::new();
        // Standard Wasm binary header: \0asm + version 1.
        out.extend_from_slice(&[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);

        let mut section_index = 0u32;

        // 0. Type section (id 1).
        {
            let mut payload = Vec::new();
            write_uleb128(&mut payload, self.types.len() as u32);
            for ty in &self.types {
                payload.push(0x60);
                write_uleb128(&mut payload, ty.params.len() as u32);
                for &p in &ty.params {
                    payload.push(p as u8);
                }
                write_uleb128(&mut payload, ty.results.len() as u32);
                for &r in &ty.results {
                    payload.push(r as u8);
                }
            }
            write_section(&mut out, 1, &payload);
            section_index += 1;
        }

        // 1. Import section (id 2): memory, indirect function table, optional stack pointer,
        //    and imported runtime functions.
        {
            let mut payload = Vec::new();
            let import_count =
                2 + usize::from(self.stack_pointer.is_some()) + self.func_imports.len();
            write_uleb128(&mut payload, import_count as u32);
            // env.__linear_memory (memory min 0)
            write_str(&mut payload, "env");
            write_str(&mut payload, "__linear_memory");
            payload.push(0x02);
            payload.push(0x00);
            write_uleb128(&mut payload, 0);
            // env.__indirect_function_table (table funcref min 0)
            write_str(&mut payload, "env");
            write_str(&mut payload, "__indirect_function_table");
            payload.push(0x01);
            payload.push(0x70);
            payload.push(0x00);
            write_uleb128(&mut payload, 0);
            // env.__stack_pointer (mut i32) if used
            if self.stack_pointer.is_some() {
                write_str(&mut payload, "env");
                write_str(&mut payload, "__stack_pointer");
                payload.push(0x03);
                payload.push(ValType::I32 as u8);
                payload.push(0x01);
            }
            // Imported functions
            for imp in &self.func_imports {
                write_str(&mut payload, "env");
                write_str(&mut payload, &imp.name);
                payload.push(0x00);
                write_uleb128(&mut payload, imp.type_idx);
            }
            write_section(&mut out, 2, &payload);
            section_index += 1;
        }

        // 2. Function section (id 3).
        {
            let mut payload = Vec::new();
            write_uleb128(&mut payload, self.defined_funcs.len() as u32);
            for func in &self.defined_funcs {
                write_uleb128(&mut payload, func.type_idx);
            }
            write_section(&mut out, 3, &payload);
            section_index += 1;
        }

        // 3. Code section (id 10).
        let code_section_index = section_index;
        let mut code_relocs = Vec::new();
        {
            let mut payload = Vec::new();
            write_uleb128(&mut payload, self.defined_funcs.len() as u32);
            for func in &self.defined_funcs {
                let body = func
                    .body
                    .as_ref()
                    .expect("every declared function must have a body");
                let locals = body.encode_locals();
                // +1 for the function-terminating `end` (0x0b).
                let total_size = locals.len() + body.code.len() + 1;
                write_uleb128(&mut payload, total_size as u32);
                payload.extend_from_slice(&locals);
                let base_offset = payload.len() as u32;
                payload.extend_from_slice(&body.code);
                payload.push(0x0b);
                for r in &body.relocs {
                    code_relocs.push(Reloc {
                        kind: r.kind,
                        offset: base_offset + r.offset,
                        index: r.index,
                        addend: r.addend,
                    });
                }
            }
            write_section(&mut out, 10, &payload);
            section_index += 1;
        }

        // 4. Data section (id 11).
        let data_section_index = section_index;
        let mut data_relocs = Vec::new();
        if !self.data_segments.is_empty() {
            let mut payload = Vec::new();
            write_uleb128(&mut payload, self.data_segments.len() as u32);
            let mut cursor = 0u32;
            for seg in &self.data_segments {
                let align = 1u32 << seg.align_log2;
                cursor = (cursor + align - 1) & !(align - 1);
                // Active segment in memory 0 with constant offset expression.
                payload.push(0x00);
                payload.push(0x41);
                write_sleb128_i32(&mut payload, cursor as i32);
                payload.push(0x0b);
                write_uleb128(&mut payload, seg.data.len() as u32);
                let base_offset = payload.len() as u32;
                payload.extend_from_slice(&seg.data);
                for r in &seg.relocs {
                    data_relocs.push(Reloc {
                        kind: r.kind,
                        offset: base_offset + r.offset,
                        index: r.index,
                        addend: r.addend,
                    });
                }
                cursor = cursor.wrapping_add(seg.data.len() as u32);
            }
            write_section(&mut out, 11, &payload);
        }

        // 5. Custom "linking" section (version 2).
        {
            let mut payload = Vec::new();
            write_uleb128(&mut payload, 2);

            // WASM_SEGMENT_INFO (5)
            if !self.data_segments.is_empty() {
                let mut sub = Vec::new();
                write_uleb128(&mut sub, self.data_segments.len() as u32);
                for seg in &self.data_segments {
                    write_str(&mut sub, &seg.name);
                    write_uleb128(&mut sub, seg.align_log2);
                    write_uleb128(&mut sub, 0);
                }
                payload.push(5);
                write_uleb128(&mut payload, sub.len() as u32);
                payload.extend_from_slice(&sub);
            }

            // WASM_SYMBOL_TABLE (8)
            {
                let mut sub = Vec::new();
                write_uleb128(&mut sub, self.symbols.len() as u32);
                for sym in &self.symbols {
                    match sym {
                        Symbol::Function {
                            flags,
                            func_idx,
                            name,
                        } => {
                            sub.push(0);
                            write_uleb128(&mut sub, *flags);
                            write_uleb128(&mut sub, *func_idx);
                            if let Some(name) = name {
                                write_str(&mut sub, name);
                            }
                        }
                        Symbol::Data {
                            flags,
                            name,
                            segment,
                            offset,
                            size,
                        } => {
                            sub.push(1);
                            write_uleb128(&mut sub, *flags);
                            write_str(&mut sub, name);
                            write_uleb128(&mut sub, *segment);
                            write_uleb128(&mut sub, *offset);
                            write_uleb128(&mut sub, *size);
                        }
                        Symbol::Global { flags, global_idx } => {
                            sub.push(2);
                            write_uleb128(&mut sub, *flags);
                            write_uleb128(&mut sub, *global_idx);
                        }
                        Symbol::Table { flags, table_idx } => {
                            sub.push(5);
                            write_uleb128(&mut sub, *flags);
                            write_uleb128(&mut sub, *table_idx);
                        }
                    }
                }
                payload.push(8);
                write_uleb128(&mut payload, sub.len() as u32);
                payload.extend_from_slice(&sub);
            }

            write_custom_section(&mut out, "linking", &payload);
        }

        // 6. Custom "reloc.CODE" section.
        if !code_relocs.is_empty() {
            write_reloc_section(&mut out, "reloc.CODE", code_section_index, &code_relocs);
        }

        // 7. Custom "reloc.DATA" section.
        if !data_relocs.is_empty() {
            write_reloc_section(&mut out, "reloc.DATA", data_section_index, &data_relocs);
        }

        // 8. Custom "target_features" section (spec 05g §3).
        {
            const FEATURES: &[&str] = &[
                "bulk-memory",
                "multivalue",
                "mutable-globals",
                "nontrapping-fptoint",
                "sign-ext",
                "simd128",
                "tail-call",
            ];
            let mut payload = Vec::new();
            write_uleb128(&mut payload, FEATURES.len() as u32);
            for feature in FEATURES {
                payload.push(b'+');
                write_str(&mut payload, feature);
            }
            write_custom_section(&mut out, "target_features", &payload);
        }

        out
    }
}

fn write_reloc_section(out: &mut Vec<u8>, name: &str, section_index: u32, relocs: &[Reloc]) {
    let mut payload = Vec::new();
    write_uleb128(&mut payload, section_index);
    write_uleb128(&mut payload, relocs.len() as u32);
    for r in relocs {
        payload.push(r.kind as u8);
        write_uleb128(&mut payload, r.offset);
        write_uleb128(&mut payload, r.index);
        if r.kind.has_addend() {
            write_sleb128_i32(&mut payload, r.addend);
        }
    }
    write_custom_section(out, name, &payload);
}

fn write_section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    write_uleb128(out, payload.len() as u32);
    out.extend_from_slice(payload);
}

fn write_custom_section(out: &mut Vec<u8>, name: &str, payload: &[u8]) {
    let mut section = Vec::with_capacity(name.len() + 5 + payload.len());
    write_str(&mut section, name);
    section.extend_from_slice(payload);
    write_section(out, 0, &section);
}

fn write_str(out: &mut Vec<u8>, s: &str) {
    write_uleb128(out, s.len() as u32);
    out.extend_from_slice(s.as_bytes());
}

pub(super) fn write_uleb128(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// 5-byte fixed-width unsigned LEB128 for linker-patchable relocation slots.
pub(super) fn write_uleb128_5(out: &mut Vec<u8>, mut value: u32) {
    for i in 0..5 {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if i < 4 {
            byte |= 0x80;
        }
        out.push(byte);
    }
}

pub(super) fn write_sleb128_i32(out: &mut Vec<u8>, mut value: i32) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        let done = (value == 0 && (byte & 0x40) == 0) || (value == -1 && (byte & 0x40) != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}

/// 5-byte fixed-width signed LEB128 for linker-patchable relocation slots.
pub(super) fn write_sleb128_5(out: &mut Vec<u8>, mut value: i32) {
    for i in 0..5 {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if i < 4 {
            byte |= 0x80;
        }
        out.push(byte);
    }
}

pub(super) fn write_sleb128_i64(out: &mut Vec<u8>, mut value: i64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        let done = (value == 0 && (byte & 0x40) == 0) || (value == -1 && (byte & 0x40) != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}
