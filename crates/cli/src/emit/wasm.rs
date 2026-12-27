//! Direct WebAssembly relocatable object (`.o`) emitter for translated regions (spec 05g).
//!
//! Replaces LLVM IR text and `clang` on WebAssembly builds by encoding each shard directly
//! into a standard linking-v2 relocatable WebAssembly object file that `rust-lld` links with
//! `alchemii-runtime`.

mod lower;
mod object;
mod play_targets;

use super::{Links, Tier, summary::FuncSummary};
use crate::lift::{CompiledRegion, region_bits};
use object::{
    FuncBody, ObjectBuilder, SymIdx, ValType,
    ValType::{I32, I64},
};
pub(super) use play_targets::play_targets;
use alchemii_runtime::region_abi::{COMPACT_FLOAT, Layout};
use std::{collections::HashMap, ops::Range};

#[derive(Clone, Copy)]
pub(super) struct PlayConfig {
    pub play_lay: alchemii_runtime::region_abi::PlayLayout,
    pub warm_profile: bool,
    pub cost: u64,
}

#[derive(Clone, Copy)]
pub(super) struct Play<'a> {
    pub config: PlayConfig,
    pub summaries: &'a [FuncSummary],
    pub tiers: &'a [Tier],
}

type Function = (SymIdx, u32);

impl FuncBody {
    fn invoke(&mut self, (sym, index): Function) {
        self.call(sym, index);
    }
    fn args(&mut self, locals: &[u32]) {
        for &local in locals {
            self.local_get(local);
        }
    }
}

/// Imported `pprt_*` runtime entry points shared across a shard.
struct Imports {
    pub verify_region_entry: (SymIdx, u32),
    pub boundary_step: (SymIdx, u32),
    pub try_library_entry: (SymIdx, u32),
    pub region_abort: (SymIdx, u32),
    pub region_exit_branch: (SymIdx, u32),
    pub region_device_tail: (SymIdx, u32),
    pub region_service_return: (SymIdx, u32),
    pub region_service_loop: (SymIdx, u32),
    pub call_direct: (SymIdx, u32),
    pub call_direct_forward: (SymIdx, u32),
    pub call_direct_backward: (SymIdx, u32),
    pub call_local: (SymIdx, u32),
    pub dispatch_next_id: (SymIdx, u32),
    pub can_link: (SymIdx, u32),
    pub slow_instruction: (SymIdx, u32),
    pub refresh_limits: (SymIdx, u32),
    pub load_slow: (SymIdx, u32),
    pub store_slow: (SymIdx, u32),
    pub store_hooks: (SymIdx, u32),
    pub load_multiple: (SymIdx, u32),
    pub store_multiple: (SymIdx, u32),
    pub psq_load: (SymIdx, u32),
    pub psq_store: (SymIdx, u32),
    pub time_base: (SymIdx, u32),
    pub mtmsr_ee: (SymIdx, u32),
    pub skip_idle: (SymIdx, u32),
    pub skip_ram_poll: (SymIdx, u32),
    pub skip_idle_leaf: (SymIdx, u32),
    pub float_compare: (SymIdx, u32),
    pub float_convert: (SymIdx, u32),
    pub float_status: (SymIdx, u32),
    pub float_generic: (SymIdx, u32),
    pub compact_float: HashMap<&'static str, (SymIdx, u32)>,
}

/// Exact defines these per shard. Play shares one copy across the entire module.
struct Helpers {
    pub widen_single: (SymIdx, u32),
    pub narrow_single: (SymIdx, u32),
    pub bswap16: (SymIdx, u32),
    pub bswap32: (SymIdx, u32),
    pub bswap64: (SymIdx, u32),
}

fn runtime_imports(obj: &mut ObjectBuilder) -> Imports {
    // Declare imported `pprt_*` runtime helpers before defined functions.
    let mut compact_float = HashMap::new();
    Imports {
        verify_region_entry: obj.import_func(
            "pprt_verify_region_entry",
            &[I32, I32, I32, I32, I32],
            &[I32],
        ),
        boundary_step: obj.import_func("pprt_boundary_step", &[I32, I64], &[]),
        try_library_entry: obj.import_func("pprt_try_library_entry", &[I32, I64], &[I32]),
        region_abort: obj.import_func(
            "pprt_region_abort",
            &[I32, I64, I32, I32, I32, I32, I32],
            &[I32],
        ),
        region_exit_branch: obj.import_func(
            "pprt_region_exit_branch",
            &[I32, I64, I32, I32, I32, I32, I32, I64],
            &[I32],
        ),
        region_device_tail: obj.import_func(
            "pprt_region_device_tail",
            &[I32, I64, I32, I32, I32, I32],
            &[],
        ),
        region_service_return: obj.import_func("pprt_region_service_return", &[I32, I64], &[]),
        region_service_loop: obj.import_func(
            "pprt_region_service_loop",
            &[I32, I64, I32, I32, I32],
            &[I32],
        ),
        call_direct: obj.import_func(
            "pprt_call_direct",
            &[I32, I64, I32, I32, I32, I32, I32, I64],
            &[I64],
        ),
        call_direct_forward: obj.import_func(
            "pprt_call_direct_forward",
            &[I32, I64, I32, I32, I32, I32, I32, I64],
            &[I64],
        ),
        call_direct_backward: obj.import_func(
            "pprt_call_direct_backward",
            &[I32, I64, I32, I32, I32, I32, I32, I64],
            &[I64],
        ),
        call_local: obj.import_func(
            "pprt_call_local",
            &[I32, I64, I32, I32, I32, I32, I64, I32, I32, I32],
            &[I64],
        ),
        dispatch_next_id: obj.import_func("pprt_dispatch_next_id", &[I32, I32], &[I32]),
        can_link: obj.import_func("pprt_can_link", &[I32, I32, I32], &[I32]),
        slow_instruction: obj.import_func("pprt_slow_instruction", &[I32, I64, I32], &[I32]),
        refresh_limits: obj.import_func("pprt_refresh_limits", &[I32, I64], &[]),
        load_slow: obj.import_func("pprt_load_slow", &[I32, I32, I32, I64, I32], &[I32]),
        store_slow: obj.import_func("pprt_store_slow", &[I32, I32, I64, I64, I32, I32], &[I32]),
        store_hooks: obj.import_func("pprt_store_hooks", &[I32, I32, I32, I32], &[]),
        load_multiple: obj.import_func("pprt_load_multiple", &[I32, I32, I32], &[I32]),
        store_multiple: obj.import_func("pprt_store_multiple", &[I32, I32, I32], &[I32]),
        psq_load: obj.import_func("pprt_psq_load", &[I32, I32, I32, I32, I32], &[I32]),
        psq_store: obj.import_func(
            "pprt_psq_store",
            &[I32, I32, I32, I32, I32, I64, I32],
            &[I32],
        ),
        time_base: obj.import_func("pprt_time_base", &[I32, I32], &[I64]),
        mtmsr_ee: obj.import_func("pprt_mtmsr_ee", &[I32, I32, I32], &[I32]),
        skip_idle: obj.import_func("pprt_skip_idle", &[I32, I64, I32], &[]),
        skip_ram_poll: obj.import_func("pprt_skip_ram_poll", &[I32, I64, I32, I32, I32], &[]),
        skip_idle_leaf: obj.import_func("pprt_skip_idle_leaf", &[I32, I64, I32, I32, I32], &[I32]),
        float_compare: obj.import_func("pprt_float_compare", &[I32, I32, I32, I32, I32, I32], &[]),
        float_convert: obj.import_func("pprt_float_convert", &[I32, I32, I32, I32], &[]),
        float_status: obj.import_func("pprt_float_status", &[I32, I32], &[]),
        float_generic: obj.import_func("pprt_float_generic", &[I32, I32], &[I32]),
        compact_float: {
            for &(name, arity) in COMPACT_FLOAT {
                let mut params = vec![I32, I32];
                params.extend(std::iter::repeat_n(I32, arity));
                let full = format!("pprt_f_{name}");
                let imported = obj.import_func(&full, &params, &[I32]);
                compact_float.insert(name, imported);
            }
            compact_float
        },
    }
}

fn exact_helpers(obj: &mut ObjectBuilder, index: usize) -> Helpers {
    // Declare internal shard helpers.
    let (h_widen_slot, h_widen_sym, h_widen_idx) = obj.declare_defined_func(
        &format!("alchemii_shard{index}_widen_single"),
        &[I32],
        &[I64],
    );
    let (h_narrow_slot, h_narrow_sym, h_narrow_idx) = obj.declare_defined_func(
        &format!("alchemii_shard{index}_narrow_single"),
        &[I64],
        &[I32],
    );
    let (h_bswap16_slot, h_bswap16_sym, h_bswap16_idx) =
        obj.declare_defined_func(&format!("alchemii_shard{index}_bswap16"), &[I32], &[I32]);
    let (h_bswap32_slot, h_bswap32_sym, h_bswap32_idx) =
        obj.declare_defined_func(&format!("alchemii_shard{index}_bswap32"), &[I32], &[I32]);
    let (h_bswap64_slot, h_bswap64_sym, h_bswap64_idx) =
        obj.declare_defined_func(&format!("alchemii_shard{index}_bswap64"), &[I64], &[I64]);
    let helpers = Helpers {
        widen_single: (h_widen_sym, h_widen_idx),
        narrow_single: (h_narrow_sym, h_narrow_idx),
        bswap16: (h_bswap16_sym, h_bswap16_idx),
        bswap32: (h_bswap32_sym, h_bswap32_idx),
        bswap64: (h_bswap64_sym, h_bswap64_idx),
    };
    obj.define_func_body(h_widen_slot, lower::build_widen_single());
    obj.define_func_body(h_narrow_slot, lower::build_narrow_single());
    obj.define_func_body(h_bswap16_slot, lower::build_bswap16());
    obj.define_func_body(h_bswap32_slot, lower::build_bswap32());
    obj.define_func_body(h_bswap64_slot, lower::build_bswap64(helpers.bswap32));

    helpers
}

/// Emit one shard as a relocatable WebAssembly `.o` object file (linking v2).
#[allow(clippy::too_many_arguments)]
pub(super) fn shard(
    index: usize,
    range: Range<usize>,
    compiled: &[&CompiledRegion],
    links: &[Vec<Links>],
    cost: u64,
    wii: bool,
    lay: &Layout,
    play: Option<Play<'_>>,
) -> Vec<u8> {
    let mut obj = ObjectBuilder::new();

    // Reserve `__stack_pointer` if any region in this shard has memory ops (for `pprt_load_slow`).
    let needs_sp = range
        .clone()
        .any(|i| super::analysis::RegionLocals::analyze(compiled[i]).has_memory);
    let sp_global = needs_sp.then(|| obj.stack_pointer());

    let imports = runtime_imports(&mut obj);
    let mut direct =
        play.map(|p| lower::play::Shard::declare(&mut obj, p, range.clone(), compiled, links));
    let helpers = if direct.is_some() {
        play_targets::import_helpers(&mut obj)
    } else {
        exact_helpers(&mut obj, index)
    };
    if let Some(shard) = &mut direct {
        shard.define_functions(&mut obj, range.clone());
    }
    // Pre-declare every region function in this shard so `pprt_call_local` and the shard region
    // table can reference their symbols regardless of ordering.
    let mut region_slots = Vec::with_capacity(range.len());
    let mut region_syms = Vec::with_capacity(range.len());
    for i in range.clone() {
        let id = i + 1;

        // Keep the local name and append the region owner marker used by
        // code_size::measure for both direct trampolines and standard bodies.
        let mut name = format!("alchemii_shard{index}_r{id}");
        if play.is_some() {
            name.push_str(&format!("::f{id}"));
        }
        let (slot, sym, _) = obj.declare_defined_func(&name, &[I32, I32, I64, I32], &[I32]);
        region_slots.push(slot);
        region_syms.push(sym);
    }

    // Build the global `alchemii_shard{index}_regions` table of function pointers.
    let table_bytes = vec![0u8; range.len() * 4];
    let table_relocs: Vec<(u32, SymIdx)> = region_syms
        .iter()
        .enumerate()
        .map(|(k, &sym)| ((k as u32) * 4, sym))
        .collect();
    obj.add_data_segment(
        &format!(".rodata.alchemii_shard{index}_regions"),
        &format!("alchemii_shard{index}_regions"),
        2,
        true,
        table_bytes,
        &table_relocs,
    );

    // Pack all multi-block regions' block-offset tables into one read-only data segment.
    let mut offsets_data = Vec::new();
    let mut region_offset_addends = Vec::with_capacity(range.len());
    for i in range.clone() {
        let region = compiled[i];
        if region.blocks.len() > 1 {
            let addend = i32::try_from(offsets_data.len()).expect("offsets table fits in i32");
            for block in &region.blocks {
                offsets_data.extend_from_slice(&block.offset.to_le_bytes());
            }
            region_offset_addends.push(Some(addend));
        } else {
            region_offset_addends.push(None);
        }
    }
    let offsets_sym = if offsets_data.is_empty() {
        None
    } else {
        Some(obj.add_data_segment(
            &format!(".rodata.alchemii_shard{index}_offsets"),
            &format!("alchemii_shard{index}_offsets"),
            2,
            false,
            offsets_data,
            &[],
        ))
    };

    // Plan the proven singles of full-tier direct Play and pack interior single-check
    // tables `(mask, (block_insns << 16))` into one shard-local read-only segment.
    let mut plans: Vec<Option<lower::residency::SinglePlan>> = Vec::with_capacity(range.len());
    let mut single_checks_data = Vec::new();
    let mut single_check_addends = Vec::with_capacity(range.len());
    for i in range.clone() {
        let region = compiled[i];
        let plan = direct
            .as_ref()
            .filter(|p| {
                p.play.summaries[i].direct_callable && p.play.tiers.get(i) != Some(&Tier::Compact)
            })
            .map(|p| lower::residency::SinglePlan::analyze(p, region, &links[i]));
        let addend = plan.as_ref().and_then(|p| {
            if region.blocks.len() > 1 && p.has_interior_checks() {
                let addend = i32::try_from(single_checks_data.len())
                    .expect("single_checks table fits in i32");
                for (bi, block) in region.blocks.iter().enumerate() {
                    let mask = if bi == 0 { 0 } else { p.blocks[bi] };
                    let info = (block.insns.len() as u32) << 16;
                    single_checks_data.extend_from_slice(&mask.to_le_bytes());
                    single_checks_data.extend_from_slice(&info.to_le_bytes());
                }
                Some(addend)
            } else {
                None
            }
        });
        plans.push(plan);
        single_check_addends.push(addend);
    }
    let single_checks_sym = if single_checks_data.is_empty() {
        None
    } else {
        Some(obj.add_data_segment(
            &format!(".rodata.alchemii_shard{index}_single_checks"),
            &format!("alchemii_shard{index}_single_checks"),
            2,
            false,
            single_checks_data,
            &[],
        ))
    };

    // Lower each region body.
    let bits = region_bits(play.is_some());
    for (local_idx, i) in range.clone().enumerate() {
        let id = i + 1;
        let slot = region_slots[local_idx];
        let offsets = region_offset_addends[local_idx].map(|addend| {
            (
                offsets_sym.expect("offsets segment exists for multi-block region"),
                addend,
            )
        });
        let single_checks = single_check_addends[local_idx].map(|addend| {
            (
                single_checks_sym.expect("single_checks segment exists"),
                addend,
            )
        });
        let callable = direct
            .as_ref()
            .filter(|p| p.play.summaries[i].direct_callable);
        let body = lower::lower_region(
            id,
            compiled[i],
            &links[i],
            cost,
            wii,
            bits,
            lay,
            &imports,
            &helpers,
            &region_syms,
            range.start,
            offsets,
            single_checks,
            plans[local_idx].as_ref(),
            sp_global,
            callable,
        );
        if let Some(shard) = callable {
            obj.define_func_body(shard.slots[&id], body);
            let trampoline = shard.trampoline(id, compiled[i], offsets, lay, &imports);
            obj.define_func_body(slot, trampoline);
        } else {
            obj.define_func_body(slot, body);
        }
    }

    obj.finish()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::lift::{CompiledRegion, Instruction, RegionBlock};
    use alchemii_ppc::{Alu, Assign, Op, Value};
    use alchemii_runtime::region_abi;

    fn sample_region() -> CompiledRegion {
        let insns = vec![
            Instruction {
                word: 0x3860_002a,
                op: Op::Assign(Assign {
                    op: Alu::Add,
                    dst: 3,
                    a: Value::Imm(0),
                    b: Value::Imm(42),
                    carry_in: false,
                    carry_out: false,
                    overflow: false,
                    record: false,
                }),
            },
            Instruction {
                word: 0x4e80_0020,
                op: Op::Branch(alchemii_ppc::Branch {
                    target: alchemii_ppc::Target::Link,
                    link: false,
                    options: 20,
                    condition: 0,
                }),
            },
        ];
        CompiledRegion {
            blocks: vec![RegionBlock {
                offset: 0,
                insns,
                fast: true,
                branch_target: None,
                fallthrough_target: None,
                split_branch: false,
                split_fallthrough: false,
            }],
            loops: Vec::new(),
            span_bytes: 8,
        }
    }

    #[test]
    fn encodes_valid_deterministic_relocatable_wasm_object() {
        let region = sample_region();
        let compiled = [&region];
        let links = vec![vec![Links::default()]];
        let lay = region_abi::layout();
        let a = shard(0, 0..1, &compiled, &links, 1, false, &lay, None);
        let b = shard(0, 0..1, &compiled, &links, 1, false, &lay, None);
        assert_eq!(a, b, "direct Wasm output must be byte-identical");
        assert_eq!(&a[0..8], b"\0asm\x01\0\0\0", "valid Wasm magic + version");

        // Verify custom linking, reloc.CODE, reloc.DATA, and target_features sections exist.
        let as_str = String::from_utf8_lossy(&a);
        assert!(as_str.contains("linking"), "missing linking section");
        assert!(as_str.contains("reloc.CODE"), "missing reloc.CODE section");
        assert!(as_str.contains("reloc.DATA"), "missing reloc.DATA section");
        assert!(
            as_str.contains("target_features"),
            "missing target_features section"
        );
        assert!(
            as_str.contains("alchemii_shard0_regions"),
            "missing exported shard table symbol"
        );
    }
}
