//! The shared Play v2 dispatcher and cold paths (spec 05g §4).
//! Table slots are function relocations. Resume metadata indexes a flat array of
//! offsets, so no data segment needs the address of another data segment.

use super::{
    CompiledRegion, FuncBody, Function, Helpers, I32, I64, Layout, Links, ObjectBuilder, Play,
    SymIdx, ValType, lower, object::BlockType,
};
use crate::{emit::summary::enters_blocks, lift::PLAY_REGION_BLOCK_BITS as BITS};
use alchemii_ppc::TransferKind;
use alchemii_runtime::region_abi::{PlayLayout, PlayUnwind};

pub(super) const MASK: u32 = (1 << BITS) - 1;
pub(super) const DIRECT: &[ValType] = &[I32; 6];
pub(super) const DRIVE: &[ValType] = &[I32, I32, I32, I32, I64, I32];
pub(super) const ACCESS: &[ValType] = &[I32; 8];

/// The shared paired load and store of floats.
pub(super) const PAIRS: [(&str, &[ValType]); 2] = [
    ("play_compact_psq_load", &[I32; 5]),
    (
        "play_compact_psq_store",
        &[I32, I32, I32, I32, I32, I64, I32],
    ),
];

// The same ordered list drives declaration in each shard and definition here.
pub(super) fn compact_accesses() -> impl Iterator<Item = (String, TransferKind, bool)> {
    use TransferKind::*;
    [
        ("1", Unsigned(1)),
        ("2", Unsigned(2)),
        ("4", Unsigned(4)),
        ("2s", SignedHalf),
        ("2r", Reverse(2)),
        ("4r", Reverse(4)),
        ("f32", Float(4)),
        ("f64", Float(8)),
        ("fi", FloatInteger),
    ]
    .into_iter()
    .flat_map(|(suffix, kind)| {
        [false, true].into_iter().filter_map(move |store| {
            if matches!((kind, store), (SignedHalf, true) | (FloatInteger, false)) {
                return None;
            }
            let op = if store { "store" } else { "load" };
            Some((format!("play_compact_{op}{suffix}"), kind, store))
        })
    })
}

fn define(
    obj: &mut ObjectBuilder,
    name: &str,
    params: &[ValType],
    results: &[ValType],
    body: FuncBody,
) -> Function {
    let (slot, sym, index) = obj.declare_defined_func_hidden(name, params, results);
    obj.define_func_body(slot, body);
    (sym, index)
}

pub(super) fn import_helpers(obj: &mut ObjectBuilder) -> Helpers {
    Helpers {
        widen_single: obj.import_func("alchemii_play_widen_single", &[I32], &[I64]),
        narrow_single: obj.import_func("alchemii_play_narrow_single", &[I64], &[I32]),
        bswap16: obj.import_func("alchemii_play_bswap16", &[I32], &[I32]),
        bswap32: obj.import_func("alchemii_play_bswap32", &[I32], &[I32]),
        bswap64: obj.import_func("alchemii_play_bswap64", &[I64], &[I64]),
    }
}

fn swap(width: usize) -> FuncBody {
    let mut f = FuncBody::new(1);
    match width {
        2 => {
            f.local_get(0);
            f.i32_const(0xff);
            f.i32_and();
            f.i32_const(8);
            f.i32_shl();
            f.local_get(0);
            f.i32_const(8);
            f.i32_shr_u();
            f.i32_const(0xff);
            f.i32_and();
            f.i32_or();
        }
        4 => {
            f.local_get(0);
            f.i32_const(8);
            f.i32_rotl();
            f.i32_const(0x00ff_00ff);
            f.i32_and();
            f.local_get(0);
            f.i32_const(8);
            f.i32_rotr();
            f.i32_const(0xff00_ff00u32 as i32);
            f.i32_and();
            f.i32_or();
        }
        _ => {
            f.local_get(0);
            f.i64x2_splat();
            f.v128_const([0; 16]);
            f.i8x16_shuffle(std::array::from_fn(|i| {
                if i < width { (width - 1 - i) as u8 } else { 16 }
            }));
            f.i64x2_extract_lane(0);
        }
    }
    f
}

/// Six-operation TwoSum midpoint fixup for exact binary32 FMA (`p + b`).
/// Given `p = a * c` (exact in f64), `b` (signed addend), and `s = f64(p + b)`
/// where both lanes are normal finite / ±0 / ±inf, nudges any lane at an exact
/// binary32 midpoint (`0x1000_0000`) by ±1 ULP according to the exact TwoSum
/// error so `f32x4.demote_f64x2_zero` rounds identically to single-rounded FMA.
fn fma_fixup() -> FuncBody {
    let mut f = FuncBody::new(3); // 0: p (v128), 1: b (v128), 2: s (v128)
    let v = f.alloc_local(ValType::V128);
    let e = f.alloc_local(ValType::V128);
    let sb = f.alloc_local(I64);
    let eb = f.alloc_local(I64);
    // v = s - p
    f.args(&[2, 0]);
    f.f64x2_sub();
    f.local_set(v);
    // e = (p - (s - v)) + (b - v)
    f.local_get(0);
    f.args(&[2, v]);
    f.f64x2_sub();
    f.f64x2_sub();
    f.args(&[1, v]);
    f.f64x2_sub();
    f.f64x2_add();
    f.local_tee(e);
    // Fast path: if exact TwoSum error is ±0.0 in both lanes, `s` is already exact.
    f.v128_const([0; 16]);
    f.f64x2_eq();
    f.i64x2_all_true();
    f.if_(BlockType::Empty);
    f.local_get(2);
    f.return_();
    f.end();
    for lane in 0..2u8 {
        f.local_get(2);
        f.i64x2_extract_lane(lane);
        f.local_tee(sb);
        f.i32_wrap_i64();
        f.i32_const(0x1fff_ffff);
        f.i32_and();
        f.i32_const(0x1000_0000);
        f.i32_eq();
        f.local_get(e);
        f.i64x2_extract_lane(lane);
        f.local_tee(eb);
        f.i64_const(1);
        f.i64_shl();
        f.i64_const(0);
        f.i64_ne();
        f.i32_and();
        f.if_(BlockType::Empty);
        f.local_get(2);
        f.local_get(sb);
        f.i64_const(-1);
        f.i64_const(1);
        f.args(&[sb, eb]);
        f.i64_xor();
        f.i64_const(0);
        f.i64_lt_s();
        f.select();
        f.i64_add();
        f.i64x2_replace_lane(lane);
        f.local_set(2);
        f.end();
    }
    f.local_get(2);
    f
}

/// Whether `1 / root` is the `frsqrte` estimate of a positive normal double (param 0, its
/// bits) whose binary64 square root `root` (param 1, its bits) is odd. The same operations
/// in the same order as `odd_root_decides` with `split_root_excess` in `alchemii-ppc`, whose
/// tests cover the argument: Dekker's exact square, then the excess of the square over the
/// input against 0.999 times `root * ulp`.
fn rsqrte_odd() -> FuncBody {
    let mut f = FuncBody::new(2); // 0: value bits (i64), 1: root bits (i64)
    let [root, scaled, high, low, square] = std::array::from_fn(|_| f.alloc_local(ValType::F64));
    // The input exponent must be 60 to 1980.
    f.local_get(0);
    f.i64_const(52);
    f.i64_shr_u();
    f.i64_const(60);
    f.i64_sub();
    f.i64_const(1980 - 60);
    f.i64_gt_u();
    f.if_(BlockType::Empty);
    f.i32_const(0);
    f.return_();
    f.end();
    f.local_get(1);
    f.f64_reinterpret_i64();
    f.local_set(root);
    // scaled = 134217729 * root; high = scaled - (scaled - root); low = root - high
    f.f64_const(134_217_729.);
    f.local_get(root);
    f.f64_mul();
    f.local_tee(scaled);
    f.args(&[scaled, root]);
    f.f64_sub();
    f.f64_sub();
    f.local_set(high);
    f.args(&[root, high]);
    f.f64_sub();
    f.local_set(low);
    f.args(&[root, root]);
    f.f64_mul();
    f.local_set(square);
    // error = ((high * high - square) + 2 * high * low) + low * low
    f.args(&[high, high]);
    f.f64_mul();
    f.local_get(square);
    f.f64_sub();
    f.f64_const(2.);
    f.local_get(high);
    f.f64_mul();
    f.local_get(low);
    f.f64_mul();
    f.f64_add();
    f.args(&[low, low]);
    f.f64_mul();
    f.f64_add();
    // excess = (square - value) + error, an exact sum's operands in either order
    f.local_get(square);
    f.local_get(0);
    f.f64_reinterpret_i64();
    f.f64_sub();
    f.f64_add();
    // excess < 0.999 * root * ulp(root)
    f.f64_const(0.999);
    f.local_get(root);
    f.f64_mul();
    f.local_get(1);
    f.i64_const(0x7ff0_0000_0000_0000);
    f.i64_and();
    f.i64_const(52 << 52);
    f.i64_sub();
    f.f64_reinterpret_i64();
    f.f64_mul();
    f.f64_lt();
    f
}

/// Check that every FPR lane in `mask` holds an exact binary32 value (comparing
/// all 64 bits against `f64(f32(x))`). Returns 1 if all pass, 0 otherwise.
fn check_singles() -> FuncBody {
    let mut f = FuncBody::new(2); // 0: fpr_base (i32), 1: mask (i32)
    let v = f.alloc_local(ValType::V128);
    let r = f.alloc_local(I32);
    let done = f.block(BlockType::Empty);
    f.local_get(1);
    f.i32_eqz();
    f.br_if(f.rel_depth(done));
    let lp = f.loop_(BlockType::Empty);
    f.local_get(1);
    f.i32_ctz();
    f.local_set(r);
    f.local_get(1);
    f.local_get(1);
    f.i32_const(1);
    f.i32_sub();
    f.i32_and();
    f.local_set(1);
    f.local_get(0);
    f.local_get(r);
    f.i32_const(4);
    f.i32_shl();
    f.i32_add();
    f.v128_load(3, 0);
    f.local_tee(v);
    f.f32x4_demote_f64x2_zero();
    f.f64x2_promote_low_f32x4();
    f.local_get(v);
    f.i64x2_eq();
    f.i64x2_all_true();
    f.i32_eqz();
    f.if_(BlockType::Empty);
    f.i32_const(0);
    f.return_();
    f.end();
    f.local_get(1);
    f.br_if(f.rel_depth(lp));
    f.end(); // end lp
    f.end(); // end done
    f.i32_const(1);
    f
}

fn quantized_single() -> FuncBody {
    let mut f = FuncBody::new(1);
    let payload = f.alloc_local(I32);
    f.local_get(0);
    f.i64_const(i64::MAX);
    f.i64_and();
    f.i64_const(f64::INFINITY.to_bits() as i64);
    f.i64_gt_u();
    f.if_(BlockType::I32);
    f.local_get(0);
    f.i64_const(32);
    f.i64_shr_u();
    f.i32_wrap_i64();
    f.i32_const(i32::MIN);
    f.i32_and();
    f.i32_const(f32::INFINITY.to_bits() as i32);
    f.i32_or();
    f.local_get(0);
    f.i64_const(29);
    f.i64_shr_u();
    f.i32_wrap_i64();
    f.i32_const(0x7fffff);
    f.i32_and();
    f.local_tee(payload);
    f.local_get(payload);
    f.i32_eqz();
    f.i32_or();
    f.i32_or();
    f.else_();
    f.local_get(0);
    f.f64_reinterpret_i64();
    f.f32_demote_f64();
    f.i32_reinterpret_f32();
    f.end();
    f
}

fn indexed(f: &mut FuncBody, sym: SymIdx, index: u32, shift: i32) {
    f.i32_const_memory_addr(sym, 0);
    f.local_get(index);
    f.i32_const(shift);
    f.i32_shl();
    f.i32_add();
}

fn indirect(dispatch: Function, count: i32, targets: SymIdx) -> FuncBody {
    let mut f = FuncBody::new(2);
    let id = f.alloc_local(I32);
    let region = f.alloc_local(I32);
    f.args(&[0, 1]);
    f.invoke(dispatch);
    f.local_tee(id);
    f.i32_const(BITS as i32);
    f.i32_shr_u();
    f.local_tee(region);
    f.i32_const(count);
    f.i32_lt_u();
    f.local_get(id);
    f.i32_const(MASK as i32);
    f.i32_and();
    f.i32_eqz();
    f.i32_and();
    f.if_(BlockType::I32);
    indexed(&mut f, targets, region, 2);
    f.i32_load(2, 0);
    f.else_();
    f.i32_const(0);
    f.end();
    f
}

fn resume(count: i32, meta: SymIdx, functions: SymIdx, offsets: SymIdx) -> FuncBody {
    let mut f = FuncBody::new(2);
    let region = f.alloc_local(I32);
    let block = f.alloc_local(I32);
    let row = f.alloc_local(I32);
    f.block(BlockType::Empty);
    f.local_get(0);
    f.i32_const(BITS as i32);
    f.i32_shr_u();
    f.local_tee(region);
    f.i32_const(count);
    f.i32_ge_u();
    f.br_if(0);
    f.local_get(0);
    f.i32_const(MASK as i32);
    f.i32_and();
    f.local_tee(block);
    indexed(&mut f, meta, region, 3);
    f.local_tee(row);
    f.i32_load(2, 4);
    f.i32_ge_u();
    f.br_if(0);
    indexed(&mut f, functions, region, 2);
    f.i32_load(2, 0);
    f.local_get(1);
    indexed(&mut f, offsets, block, 2);
    f.local_get(row);
    f.i32_load(2, 0); // byte start within all_offsets
    f.i32_add();
    f.i32_load(2, 0);
    f.i32_sub();
    f.return_();
    f.end();
    f.i32_const(0);
    f.i32_const(0);
    f
}

/// Go on at a target known only at run time, in the host frame of the function that leaves for
/// it: enter the direct function there at the target's block. Without one, or when the caller
/// may not go on, unwind to dispatch at the target. The caller published every register.
fn tail_lookup(
    lay: &Layout,
    driver: &Driver,
    dispatch: Function,
    resume: Function,
    unwind: Function,
) -> FuncBody {
    let mut f = FuncBody::new(5); // machine, cd, target, expected LR, host depth
    let id = f.alloc_local(I32);
    let function = f.alloc_local(I32);
    let base = f.alloc_local(I32);
    f.block(BlockType::Empty);
    f.local_get(0);
    f.i32_load8_u(0, lay.entry_check_needed);
    f.local_get(1);
    f.i32_const(0);
    f.i32_le_s();
    f.i32_or();
    f.br_if(0);
    f.args(&[0, 2]);
    f.invoke(dispatch);
    f.local_tee(id);
    f.local_get(2);
    f.invoke(resume);
    f.local_set(base);
    f.local_tee(function);
    f.i32_eqz();
    f.br_if(0);
    f.args(&[0, id]);
    f.i32_const(MASK as i32);
    f.i32_and();
    f.args(&[1, base, 3, 4, function]);
    f.return_call_indirect(driver.signature, driver.table);
    f.end();
    f.args(&[0, 1, 2]);
    f.i32_const(PlayUnwind::ExternalBranch as i32);
    f.local_get(4);
    f.invoke(unwind);
    f
}

struct Driver {
    enter: Function,
    boundary: Function,
    returned: Function,
    redispatch: Function,
    table: SymIdx,
    signature: u32,
}

impl Driver {
    #[allow(clippy::too_many_arguments)]
    fn body(
        &self,
        lay: &Layout,
        p: PlayLayout,
        count: i32,
        meta: SymIdx,
        functions: SymIdx,
        offsets: SymIdx,
    ) -> FuncBody {
        // (machine, function, entry, base, deadline, dispatch depth)
        let mut f = FuncBody::new(6);
        let deadline = f.alloc_local(I64);
        let packed = f.alloc_local(I64);
        let stale = f.alloc_local(I32);
        let dirty = f.alloc_local(I32);
        let lr = f.alloc_local(I32);
        let cd = f.alloc_local(I32);
        let next = f.alloc_local(I32);
        let region = f.alloc_local(I32);
        let block = f.alloc_local(I32);
        let row = f.alloc_local(I32);
        f.local_get(0);
        f.i64_load(3, p.deadline);
        f.local_set(deadline);
        f.args(&[0, 4]);
        f.i64_store(3, p.deadline);
        for (slot, off) in [(stale, p.stale), (dirty, p.code_dirty)] {
            f.local_get(0);
            f.i32_load(2, off);
            f.local_set(slot);
        }
        f.args(&[0, 4]);
        f.invoke(self.enter);
        f.local_set(cd);
        let finish = f.block(BlockType::Empty);
        f.loop_(BlockType::Empty);
        f.local_get(cd);
        f.i32_const(0);
        f.i32_le_s();
        f.if_(BlockType::Empty);
        f.args(&[0, 4]);
        f.invoke(self.boundary);
        f.i32_const(0);
        f.local_set(next);
        f.br(f.rel_depth(finish));
        f.end();
        f.args(&[0, 5]);
        f.i32_store(2, p.entry_depth);
        f.local_get(0);
        f.i32_const(0);
        f.i32_store(2, p.stale);
        f.args(&[0, 2, cd, 3, 0]);
        f.i32_load(2, lay.lr);
        f.i32_const(-4);
        f.i32_and();
        f.local_tee(lr);
        f.i32_const(0);
        f.local_get(1);
        f.call_indirect(self.signature, self.table);
        f.local_tee(cd);
        f.i32_const(i32::MIN);
        f.i32_eq();
        f.if_(BlockType::I64);
        f.args(&[0, 4, 5]);
        f.invoke(self.redispatch);
        f.else_();
        f.args(&[0, cd, lr, 4, 5]);
        f.invoke(self.returned);
        f.end();
        f.local_tee(packed);
        f.i32_wrap_i64();
        f.local_set(next);
        f.local_get(packed);
        f.i64_const(32);
        f.i64_shr_u();
        f.i32_wrap_i64();
        f.local_tee(cd);
        f.i32_eqz();
        f.br_if(1);
        // Inline resume(next, m.pc) lookup: avoids a function call on every region transition.
        f.local_get(next);
        f.i32_const(BITS as i32);
        f.i32_shr_u();
        f.local_tee(region);
        f.i32_const(count);
        f.i32_ge_u();
        f.br_if(1);
        f.local_get(next);
        f.i32_const(MASK as i32);
        f.i32_and();
        f.local_tee(block);
        indexed(&mut f, meta, region, 3);
        f.local_tee(row);
        f.i32_load(2, 4);
        f.i32_ge_u();
        f.br_if(1);
        indexed(&mut f, functions, region, 2);
        f.i32_load(2, 0);
        f.local_tee(1);
        f.i32_eqz();
        f.br_if(1);
        f.local_get(0);
        f.i32_load(2, lay.pc);
        indexed(&mut f, offsets, block, 2);
        f.local_get(row);
        f.i32_load(2, 0);
        f.i32_add();
        f.i32_load(2, 0);
        f.i32_sub();
        f.local_set(3);
        f.local_get(block);
        f.local_set(2);
        f.local_get(cd);
        f.i32_const(1);
        f.i32_sub();
        f.local_set(cd);
        f.br(0);
        f.end();
        f.end();
        f.args(&[0, deadline]);
        f.i64_store(3, p.deadline);
        f.args(&[0, stale, 0]);
        f.i32_load(2, p.code_dirty);
        f.local_get(dirty);
        f.i32_ne();
        f.i32_or();
        f.i32_store(2, p.stale);
        f.local_get(next);
        f
    }
}

// Only the originating nested frame increments an unwind counter.
fn count(f: &mut FuncBody, p: PlayLayout, depth: u32, cause: u32) {
    f.local_get(depth);
    f.if_(BlockType::Empty);
    let addr = f.alloc_local(I32);
    f.args(&[0, cause]);
    f.i32_const(3);
    f.i32_shl();
    f.i32_add();
    f.local_tee(addr);
    f.local_get(addr);
    f.i64_load(3, p.unwinds);
    f.i64_const(1);
    f.i64_add();
    f.i64_store(3, p.unwinds);
    f.end();
}

fn exits(
    obj: &mut ObjectBuilder,
    lay: &Layout,
    p: PlayLayout,
    sync: Function,
    abort: Function,
) -> (Function, Function) {
    let mut f = FuncBody::new(5); // m, cd, target, cause, depth
    count(&mut f, p, 4, 3);
    f.args(&[0, 1]);
    f.invoke(sync);
    f.args(&[0, 2]);
    f.i32_store(2, lay.pc);
    f.i32_const(i32::MIN);
    let unwind = define(obj, "alchemii_play_unwind", &[I32; 5], &[I32], f);
    let mut f = FuncBody::new(6); // m, cd, pc, info, kind, depth
    let cause = f.alloc_local(I32);
    f.i32_const(PlayUnwind::SlowInstruction as i32);
    f.i32_const(PlayUnwind::Device as i32);
    f.i32_const(PlayUnwind::BlockAbort as i32);
    for kind in [1, 2] {
        f.local_get(4);
        f.i32_const(kind);
        f.i32_eq();
        f.select();
    }
    f.local_set(cause);
    count(&mut f, p, 5, cause);
    f.args(&[0, 1]);
    f.i64_const(0);
    f.args(&[2, 3, 4]);
    f.invoke(abort);
    f.i32_const(i32::MIN);
    let abort = define(obj, "alchemii_play_abort", &[I32; 6], &[I32], f);
    (unwind, abort)
}

fn load_cold(sp_global: (SymIdx, u32), p: PlayLayout, load_slow: Function) -> FuncBody {
    // (m: i32, ea: i32, width: i32, delta: i32, cd: i32) -> (status: i32, val: i64)
    let mut f = FuncBody::new(5);
    let sp = f.alloc_local(I32);
    let status = f.alloc_local(I32);
    let val = f.alloc_local(I64);
    f.global_get(sp_global.0, sp_global.1);
    f.i32_const(16);
    f.i32_sub();
    f.local_tee(sp);
    f.global_set(sp_global.0, sp_global.1);
    f.args(&[0, 1, 2]);
    // access_time = m.slice_end - i64::from(cd) + u64::from(delta)
    f.local_get(0);
    f.i64_load(3, p.slice_end);
    f.local_get(4);
    f.i64_extend_i32_s();
    f.i64_sub();
    f.local_get(3);
    f.i64_extend_i32_u();
    f.i64_add();
    f.local_get(sp);
    f.invoke(load_slow);
    f.local_set(status);
    f.local_get(sp);
    f.i64_load(3, 0);
    f.local_set(val);
    f.local_get(sp);
    f.i32_const(16);
    f.i32_add();
    f.global_set(sp_global.0, sp_global.1);
    f.local_get(status);
    f.local_get(val);
    f
}

fn store_cold(p: PlayLayout, store_slow: Function) -> FuncBody {
    // (m: i32, ea: i32, val: i64, delta: i32, cd: i32, width: i32, pc: i32) -> status: i32
    let mut f = FuncBody::new(7);
    f.args(&[0, 1, 2]);
    f.local_get(0);
    f.i64_load(3, p.slice_end);
    f.local_get(4);
    f.i64_extend_i32_s();
    f.i64_sub();
    f.local_get(3);
    f.i64_extend_i32_u();
    f.i64_add();
    f.args(&[5, 6]);
    f.invoke(store_slow);
    f
}

/// Call the direct function that has `target` as an entry at any of its blocks, where
/// `alchemii_play_indirect` finds none that starts there. Without one, unwind to dispatch.
fn call_lookup(
    dispatch: Function,
    resume: Function,
    call_at: Function,
    unwind: Function,
) -> FuncBody {
    let mut f = FuncBody::new(5); // machine, cd, target, return PC, host depth
    let id = f.alloc_local(I32);
    let function = f.alloc_local(I32);
    let base = f.alloc_local(I32);
    f.args(&[0, 2]);
    f.invoke(dispatch);
    f.local_tee(id);
    f.local_get(2);
    f.invoke(resume);
    f.local_set(base);
    f.local_tee(function);
    f.if_(BlockType::Empty);
    f.args(&[0, function, 1, 2, 3, 4, id]);
    f.i32_const(MASK as i32);
    f.i32_and();
    f.local_get(base);
    f.return_call(call_at.0, call_at.1);
    f.end();
    f.args(&[0, 1, 2]);
    f.i32_const(PlayUnwind::IndirectCall as i32);
    f.local_get(4);
    f.invoke(unwind);
    f
}

/// The shared call of the compact tier: the guard, the call and the check after it. `later`
/// takes the callee's block and the PC of its first block too, for a call into its middle.
fn compact_call(
    driver: &Driver,
    lay: &Layout,
    p: PlayLayout,
    unwind: Function,
    later: bool,
) -> FuncBody {
    // machine, function, cd, target, return PC, host depth, and with `later` block, base
    let mut f = FuncBody::new(if later { 8 } else { 6 });
    f.local_get(0);
    f.i32_load8_u(0, lay.entry_check_needed);
    f.if_(BlockType::Empty);
    f.args(&[0, 2, 3]);
    f.i32_const(PlayUnwind::CallGuard as i32);
    f.local_get(5);
    f.invoke(unwind);
    f.return_();
    f.end();
    f.local_get(0);
    if later {
        f.args(&[6, 2, 7, 4, 5]);
    } else {
        f.i32_const(0);
        f.args(&[2, 3, 4, 5]);
    }
    f.i32_const(1);
    f.i32_add();
    f.local_get(1);
    f.call_indirect(driver.signature, driver.table);
    f.local_tee(2);
    f.i32_const(i32::MIN);
    f.i32_eq();
    f.if_(BlockType::Empty);
    f.local_get(2);
    f.return_();
    f.end();
    f.local_get(0);
    f.i32_load(2, p.stale);
    f.local_get(0);
    f.i32_load8_u(0, lay.entry_check_needed);
    f.i32_or();
    f.if_(BlockType::Empty);
    f.args(&[0, 2, 4]);
    f.i32_const(PlayUnwind::Invalidation as i32);
    f.local_get(5);
    f.invoke(unwind);
    f.return_();
    f.end();
    f.local_get(2);
    f
}

pub(in crate::emit) fn play_targets(
    compiled: &[&CompiledRegion],
    links: &[Vec<Links>],
    lay: &Layout,
    wii: bool,
    play: Play<'_>,
) -> Vec<u8> {
    let mut obj = ObjectBuilder::new();
    let imports = super::runtime_imports(&mut obj);
    let dispatch = obj.import_func("pprt_dispatch_next_id", &[I32, I32], &[I32]);
    let p = play.config.play_lay;
    let driver = Driver {
        enter: obj.import_func("pprt_play_enter_slice", &[I32, I64], &[I32]),
        boundary: obj.import_func("pprt_boundary_step", &[I32, I64], &[]),
        returned: obj.import_func("pprt_play_return", &[I32, I32, I32, I64, I32], &[I64]),
        redispatch: obj.import_func("pprt_play_redispatch", &[I32, I64, I32], &[I64]),
        table: obj.indirect_table_sym(),
        signature: obj.intern_type(DIRECT, &[I32]),
    };
    let sync = obj.import_func("pprt_play_sync_exit", &[I32, I32], &[]);
    let abort = obj.import_func("pprt_play_abort", &[I32, I32, I64, I32, I32, I32], &[]);
    let count = compiled.len() + 1;
    let mut targets = Vec::new();
    let mut functions = Vec::new();
    let mut meta = vec![0; 8];
    let mut offsets = Vec::new();
    for (i, s) in play.summaries.iter().enumerate() {
        let start = offsets.len() as u32;
        if s.direct_callable {
            let sym = obj
                .import_func(&format!("alchemii_play_f{}", i + 1), DIRECT, &[I32])
                .0;
            let slot = ((i + 1) as u32 * 4, sym);
            // Also a library entry: a linked call enters its direct function too. Only dispatch
            // offers the entry to the runtime's routine first.
            targets.push(slot);
            // A later library entry leaves only the first block, unless that is one too.
            let entries = if enters_blocks(&links[i]) {
                compiled[i].blocks.len()
            } else {
                usize::from(links[i][0].library_options == 0)
            };
            if entries != 0 {
                functions.push(slot);
                for b in &compiled[i].blocks[..entries] {
                    offsets.extend_from_slice(&b.offset.to_le_bytes());
                }
            }
        }
        meta.extend_from_slice(&start.to_le_bytes());
        meta.extend_from_slice(&((offsets.len() as u32 - start) / 4).to_le_bytes());
    }
    if offsets.is_empty() {
        offsets.resize(4, 0);
    }
    let mut data = |name: &str, bytes, relocs: &[(u32, SymIdx)]| {
        obj.add_data_segment(&format!(".rodata.{name}"), name, 2, false, bytes, relocs)
    };
    // Follow the same eligibility as indirect dispatch. Warm every region of a
    // mixed profile, full and compact, using the reserved non-executing depth:
    // compact code a scene runs once otherwise compiles at its first call.
    let warm: Vec<_> = targets
        .iter()
        .filter(|_| play.config.warm_profile)
        .enumerate()
        .map(|(i, &(_, sym))| (i as u32 * 4, sym))
        .collect();
    let warm_table =
        (!warm.is_empty()).then(|| data("warm.targets", vec![0; warm.len() * 4], &warm));
    let targets = data("targets", vec![0; count * 4], &targets);
    let functions = data("resume.functions", vec![0; count * 4], &functions);
    let meta = data("resume.meta", meta, &[]);
    let offsets = data("resume.all_offsets", offsets, &[]);
    if play.config.warm_profile {
        let mut f = FuncBody::new(0);
        if let Some(table) = warm_table {
            let i = f.alloc_local(I32);
            f.loop_(BlockType::Empty);
            for _ in 0..5 {
                f.i32_const(0);
            }
            f.i32_const(-1);
            indexed(&mut f, table, i, 2);
            f.i32_load(2, 0);
            f.call_indirect(driver.signature, driver.table);
            f.drop_();
            f.local_get(i);
            f.i32_const(1);
            f.i32_add();
            f.local_tee(i);
            f.i32_const(warm.len() as i32);
            f.i32_lt_u();
            f.br_if(0);
            f.end();
        }
        define(&mut obj, "warm_direct_regions", &[], &[], f);
    }
    define(
        &mut obj,
        "alchemii_play_indirect",
        &[I32, I32],
        &[I32],
        indirect(dispatch, count as i32, targets),
    );
    let resume = define(
        &mut obj,
        "alchemii_play_resume",
        &[I32, I32],
        &[I32, I32],
        resume(count as i32, meta, functions, offsets),
    );
    define(
        &mut obj,
        "alchemii_play_drive",
        DRIVE,
        &[I32],
        driver.body(lay, p, count as i32, meta, functions, offsets),
    );
    let (unwind, abort) = exits(&mut obj, lay, p, sync, abort);
    define(
        &mut obj,
        "alchemii_play_tail_lookup",
        &[I32; 5],
        &[I32],
        tail_lookup(lay, &driver, dispatch, resume, unwind),
    );
    let helpers = Helpers {
        widen_single: define(
            &mut obj,
            "alchemii_play_widen_single",
            &[I32],
            &[I64],
            lower::build_widen_single(),
        ),
        narrow_single: define(
            &mut obj,
            "alchemii_play_narrow_single",
            &[I64],
            &[I32],
            lower::build_narrow_single(),
        ),
        bswap16: define(&mut obj, "alchemii_play_bswap16", &[I32], &[I32], swap(2)),
        bswap32: define(&mut obj, "alchemii_play_bswap32", &[I32], &[I32], swap(4)),
        bswap64: define(&mut obj, "alchemii_play_bswap64", &[I64], &[I64], swap(8)),
    };
    define(
        &mut obj,
        "alchemii_play_quantized_single",
        &[I64],
        &[I32],
        quantized_single(),
    );
    define(
        &mut obj,
        "alchemii_play_fma_fixup",
        &[ValType::V128; 3],
        &[ValType::V128],
        fma_fixup(),
    );
    define(
        &mut obj,
        "alchemii_play_rsqrte_odd",
        &[I64, I64],
        &[I32],
        rsqrte_odd(),
    );
    define(
        &mut obj,
        "alchemii_play_check_singles",
        &[I32, I32],
        &[I32],
        check_singles(),
    );
    let sp_global = obj.stack_pointer();
    let load = define(
        &mut obj,
        "alchemii_play_load_cold",
        &[I32, I32, I32, I32, I32],
        &[I32, I64],
        load_cold(sp_global, p, imports.load_slow),
    );
    let store = define(
        &mut obj,
        "alchemii_play_store_cold",
        &[I32, I32, I64, I32, I32, I32, I32],
        &[I32],
        store_cold(p, imports.store_slow),
    );
    define(
        &mut obj,
        "play_compact_call",
        &[I32; 6],
        &[I32],
        compact_call(&driver, lay, p, unwind, false),
    );
    let call_at = define(
        &mut obj,
        "play_compact_call_at",
        &[I32; 8],
        &[I32],
        compact_call(&driver, lay, p, unwind, true),
    );
    define(
        &mut obj,
        "alchemii_play_call_lookup",
        &[I32; 5],
        &[I32],
        call_lookup(dispatch, resume, call_at, unwind),
    );
    let access = lower::CompactAccess {
        lay,
        wii,
        imports: &imports,
        helpers: &helpers,
        play: play.config,
        load,
        store,
        abort,
    };
    for (name, kind, is_store) in compact_accesses() {
        define(&mut obj, &name, ACCESS, &[I32], access.body(kind, is_store));
    }
    for ((name, params), is_store) in PAIRS.into_iter().zip([false, true]) {
        define(&mut obj, name, params, &[I32], access.pair(is_store));
    }
    obj.finish()
}
