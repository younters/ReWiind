//! Stage 4 writes a game crate around the runtime. Native shards are LLVM IR
//! compiled by clang. Wasm shards are relocatable objects ready for rust-lld.

mod analysis;
mod library;
mod llvm;
pub mod native;
mod summary;
mod wasm;

use crate::lift::{CompiledRegion, Program, Region};
pub(crate) use llvm::Tier;
use alchemii_disc::Identity;
use alchemii_ppc::{Op, Target};
use alchemii_runtime::{Config, INTERFACE_VERSION};
use std::{collections::HashMap, fmt::Write as _, fs, io, path::Path};

const TARGET_INSNS_PER_SHARD: usize = 25_000;

fn package(name: &str, source_key: &str) -> String {
    // Distinguish generated inputs in Cargo's shared target directory even when
    // two source trees have the same relative paths and file timestamps.
    format!(
        "[package]\nname = \"{name}\"\nversion = \"0.0.0-source-{source_key}\"\nedition = \"2024\"\nlicense = \"MIT\"\npublish = false\n"
    )
}

fn runtime_path() -> String {
    crate_path("runtime")
}

fn crate_path(name: &str) -> String {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the CLI crate is in the workspace")
        .join(name);
    serde_json::to_string(&base.to_string_lossy()).expect("a path string is JSON serializable")
}

// A run of unsampled regions shorter than this stays with its sampled neighbours, so the split
// does not make many tiny shards.
const MIN_COLD_INSNS: usize = 4_000;

/// Spec 05 section 6: which compiled regions a recorded run sampled or reached in the fallback.
/// Code neither names is compiled at a lower optimisation level.
pub fn hot_regions(
    regions: &[Region<'_>],
    program: &Program,
    entries: &[alchemii_runtime::LearnedEntry],
) -> Vec<bool> {
    let mut hot = vec![false; program.compiled.len()];
    let hashes: Vec<_> = regions
        .iter()
        .map(|region| alchemii_runtime::section_sha256(region.bytes))
        .collect();
    for entry in entries {
        let Some(index) = regions
            .iter()
            .enumerate()
            .position(|(index, region)| crate::lift::names_section(region, &hashes[index], entry))
        else {
            continue;
        };
        let slots = &program.regions[index];
        let slot = entry.offset as usize / 4;
        // The block start at or before the slot names its region.
        let id = (slot.saturating_sub(64)..=slot.min(slots.len().saturating_sub(1)))
            .rev()
            .filter_map(|slot| slots.get(slot).copied())
            .find(|&id| id != 2)
            .filter(|&id| id >= 1 << program.region_bits);
        if let Some(id) = id {
            hot[((id >> program.region_bits) - 1) as usize] = true;
        }
    }
    // Short cold runs join the hot code around them.
    let mut start = 0;
    while start < hot.len() {
        let mut end = start;
        while end < hot.len() && hot[end] == hot[start] {
            end += 1;
        }
        let insns: usize = program.compiled[start..end]
            .iter()
            .map(CompiledRegion::instruction_count)
            .sum();
        if !hot[start] && insns < MIN_COLD_INSNS && (start > 0 || end < hot.len()) {
            hot[start..end].fill(true);
        }
        start = end;
    }
    hot
}

// The lifter can share identical code across sections. Assign each section its own
// dispatch slots so one section can be invalidated without guarding the others.
struct Emission<'a> {
    bits: u32,
    entries: Vec<Vec<u32>>,
    compiled: Vec<&'a CompiledRegion>,
    hot: Option<Vec<bool>>,
    /// Spec 05c: the tier of each region (empty: every region full).
    tiers: Vec<Tier>,
    /// Spec 05c §4: the policy of a tiered build, which the run report names.
    policy: Option<&'static str>,
}

impl<'a> Emission<'a> {
    fn new(program: &'a Program, hot: Option<&[bool]>, tiers: Option<&[Tier]>) -> Self {
        let mut emission = Self {
            bits: program.region_bits,
            entries: program.regions.clone(),
            compiled: program.compiled.iter().collect(),
            hot: hot.map(<[bool]>::to_vec),
            tiers: tiers.map(<[Tier]>::to_vec).unwrap_or_default(),
            policy: None,
        };
        let mut owners = vec![None; program.compiled.len()];
        let mask = (1 << program.region_bits) - 1;
        let mut aliases = HashMap::new();
        for (section, slots) in emission.entries.iter_mut().enumerate() {
            aliases.clear();
            for id in slots.iter_mut().filter(|id| **id > mask) {
                let index = ((*id >> program.region_bits) - 1) as usize;
                if *owners[index].get_or_insert(section) == section {
                    continue;
                }
                let alias = *aliases.entry(index).or_insert_with(|| {
                    emission.compiled.push(&program.compiled[index]);
                    if let Some(hot) = &mut emission.hot {
                        hot.push(hot[index]);
                    }
                    if !emission.tiers.is_empty() {
                        emission.tiers.push(emission.tiers[index]);
                    }
                    (emission.compiled.len() as u32) << program.region_bits
                });
                *id = alias | (*id & mask);
            }
        }
        emission
    }
}

fn shard_ranges(compiled: &[&CompiledRegion], hot: Option<&[bool]>) -> Vec<std::ops::Range<usize>> {
    if compiled.is_empty() {
        return Vec::new();
    }
    let is_hot = |i: usize| hot.is_none_or(|hot| hot[i]);
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut insns = 0;
    for (i, region) in compiled.iter().enumerate() {
        let n = region.instruction_count();
        if insns > 0 && (insns + n > TARGET_INSNS_PER_SHARD || is_hot(i) != is_hot(start)) {
            ranges.push(start..i);
            start = i;
            insns = 0;
        }
        insns += n;
    }
    if start < compiled.len() {
        ranges.push(start..compiled.len());
    }
    ranges
}

#[allow(clippy::too_many_arguments)]
pub fn write(
    root: &Path,
    source_key: &str,
    identity: &Identity,
    executable_hash: [u8; 32],
    translation: Option<(&[Region<'_>], &Program)>,
    hot: Option<&[bool]>,
    tiers: Option<(&'static str, &[Tier])>,
    config: Config,
    fast_float: bool,
    play_codegen: bool,
    target_wasm: bool,
) -> io::Result<()> {
    let version = if play_codegen {
        alchemii_runtime::PLAY_INTERFACE_VERSION
    } else {
        INTERFACE_VERSION
    };
    let emission = translation.map(|(_, program)| Emission {
        policy: tiers.map(|(policy, _)| policy),
        ..Emission::new(program, hot, tiers.map(|(_, tiers)| tiers))
    });
    let runtime = runtime_path();
    let default_features = if cfg!(feature = "nod-formats") {
        r#""nod-formats""#
    } else {
        ""
    };
    let runtime_features = if play_codegen {
        r#", features = ["play-v2"]"#
    } else if fast_float {
        r#", features = ["fast-float"]"#
    } else {
        ""
    };
    let mut manifest = package("alchemii-game", source_key);
    if emission.is_some() {
        manifest.push_str("build = \"build.rs\"\n");
    }
    writeln!(manifest, "[workspace]\nresolver = \"3\"\n\n[profile.release]\ncodegen-units = 2\n\n[features]\ndefault = [{default_features}]\nnod-formats = [\"alchemii-runtime/nod-formats\"]\nwindow = [\"alchemii-runtime/window\"]\ngpu = [\"alchemii-runtime/gpu\"]\ngui = [\"window\", \"dep:alchemii-gui-rune\"]\n\n[dependencies]\nalchemii-runtime = {{ path = {runtime}, default-features = false{runtime_features} }}").expect("writing to a String cannot fail");
    let gui = crate_path("gui-rune");
    writeln!(manifest, "[target.'cfg(not(target_arch = \"wasm32\"))'.dependencies]\nalchemii-runtime = {{ path = {runtime}, default-features = false, features = [\"desktop\"] }}\nalchemii-gui-rune = {{ path = {gui}, optional = true }}").expect("writing to a String cannot fail");
    fs::create_dir_all(root.join("src"))?;
    fs::write(root.join("Cargo.toml"), manifest)?;
    fs::write(
        root.join("Cargo.lock"),
        include_bytes!("../../../Cargo.lock"),
    )?;

    if let (Some((regions, _)), Some(emission)) = (translation, emission) {
        let tables = write_translation(
            root,
            regions,
            &emission,
            config,
            fast_float,
            play_codegen,
            target_wasm,
        )?;
        if play_codegen && !target_wasm {
            fs::create_dir_all(root.join("library"))?;
            let module = library::module(
                identity,
                executable_hash,
                config,
                regions,
                &emission,
                &tables.shards,
                &tables.boundary,
            );
            if let Some(target) = native::target() {
                let object = module.tables.object(target).map_err(io::Error::other)?;
                fs::write(root.join("library/game.o"), object)?;
            } else {
                fs::write(root.join("library/game.ll"), module.text())?;
            }
        }
    } else {
        fs::write(
            root.join("src/lib.rs"),
            format!(
                "use alchemii_runtime::RuntimeTable;\npub static TRANSLATED: RuntimeTable = RuntimeTable {{ version: {version}, regions: &[] }};\n"
            ),
        )?;
    }
    fs::write(
        root.join("src/main.rs"),
        format!(
            r#"#[cfg(not(target_arch = "wasm32"))]
fn main() {{
    use alchemii_runtime::{{Config, Profile, desktop}};
    let mut args = std::env::args_os().skip(1);
    let disc = args.next().unwrap_or_default();
    let expected = desktop::DiscIdentity {{ identifier: {:?}, number: {}, revision: {}, dol_hash: {:?} }};
    let config = Config {{ profile: Profile::{profile}, pvr: {}, core_hz: {}, bus_hz: {}, cycles_per_instruction: {}, pal: {} }};
    // The GUI build draws the window with Rune (docs/rune-gui-rust.md).
    #[cfg(feature = "gui")]
    alchemii_gui_rune::install();
    match desktop::run(std::path::Path::new(&disc), &expected, &alchemii_game::TRANSLATED, config, args, cfg!(feature = "window")) {{
        Ok(0) => {{}}
        Ok(status) => std::process::exit(i32::from(status)),
        Err(error) => {{
            eprintln!("alchemii-game: {{error}}");
            std::process::exit(1);
        }}
    }}
}}

#[cfg(target_arch = "wasm32")]
fn main() {{
    let mut machine = alchemii_runtime::Machine::new(
        alchemii_runtime::Config::new(alchemii_runtime::Profile::{profile}),
        alchemii_runtime::NullBus,
    );
    machine.install(&alchemii_game::TRANSLATED).unwrap();
    std::hint::black_box(machine);
}}
"#,
            identity.identifier,
            identity.disc_number,
            identity.revision,
            executable_hash,
            config.pvr,
            config.core_hz,
            config.bus_hz,
            config.cycles_per_instruction,
            config.pal,
            profile = format_args!("{:?}", config.profile),
        ),
    )?;
    Ok(())
}

/// Where the game has the first block of the region with this index.
fn place(regions: &[Region<'_>], emission: &Emission<'_>, index: u32) -> Option<String> {
    let id = index.checked_add(1)? << emission.bits;
    let (region, slot) = regions
        .iter()
        .zip(&emission.entries)
        .find_map(|(region, slots)| Some((region, slots.iter().position(|&slot| slot == id)?)))?;
    let offset = 4 * slot as u32;
    Some(match region.section.address {
        Some(address) => format!("{:#010x}", address.wrapping_add(offset)),
        // A module's sections have no address before the game loads them.
        None => format!(
            "module {} section {} offset {offset:#x}",
            region.module, region.section.index
        ),
    })
}

/// What a game library's descriptor needs of the translation.
struct Tables {
    /// The number of regions in each shard.
    shards: Vec<usize>,
    boundary: Vec<u8>,
}

fn write_translation(
    root: &Path,
    regions: &[Region<'_>],
    emission: &Emission<'_>,
    config: Config,
    fast_float: bool,
    play_codegen: bool,
    target_wasm: bool,
) -> io::Result<Tables> {
    let version = if play_codegen {
        alchemii_runtime::PLAY_INTERFACE_VERSION
    } else {
        INTERFACE_VERSION
    };

    let hot = emission.hot.as_deref();
    let ranges = shard_ranges(&emission.compiled, hot);
    let mut links = region_links(&emission.compiled, &emission.entries, emission.bits);
    mark_library_entries(
        regions,
        &emission.entries,
        &mut links,
        emission.bits,
        play_codegen,
    );
    let cost = u64::from(config.cycles_per_instruction);
    let wii = config.profile == alchemii_runtime::Profile::Wii;
    let layout = alchemii_runtime::region_abi::layout();
    let tiers = &emission.tiers;
    let warm_profile = target_wasm
        && play_codegen
        && tiers.contains(&Tier::Full)
        && tiers.contains(&Tier::Compact);
    let play_layout = play_codegen.then(alchemii_runtime::region_abi::play_layout);
    let summaries = if play_codegen {
        summary::analyze(&emission.compiled, &links, target_wasm)
    } else {
        Vec::new()
    };
    if target_wasm {
        fs::create_dir_all(root.join("wasm"))?;
        fs::write(root.join("build.rs"), BUILD_SCRIPT_DIRECT_WASM)?;
        let play = play_layout.map(|play_lay| wasm::Play {
            config: wasm::PlayConfig {
                play_lay,
                warm_profile,
                cost,
            },
            summaries: &summaries,
            tiers,
        });
        if let Some(play) = play {
            fs::write(
                root.join("wasm/play_targets.o"),
                wasm::play_targets(&emission.compiled, &links, &layout, wii, play),
            )?;
        }
        for (shard, range) in ranges.iter().enumerate() {
            for i in range.clone() {
                for link in &mut links[i] {
                    link.same_shard = link
                        .branch
                        .is_some_and(|id| range.contains(&(((id >> emission.bits) - 1) as usize)));
                }
            }
            let object = wasm::shard(
                shard,
                range.clone(),
                &emission.compiled,
                &links,
                cost,
                wii,
                &layout,
                play,
            );
            fs::write(root.join(format!("wasm/shard{shard:03}.o")), object)?;
        }
    } else {
        let play = play_layout.map(|play_lay| llvm::PlayConfig { play_lay });
        fs::create_dir_all(root.join("llvm"))?;
        let build_script = if native::enabled() {
            BUILD_SCRIPT.replace(r#"println!("cargo:rerun-if-changed=llvm");"#, native::LINK)
        } else {
            BUILD_SCRIPT.to_owned()
        };
        fs::write(root.join("build.rs"), build_script)?;
        // The build script sizes its clang pool with the CLI's job rule (spec 05 section 8.4).
        fs::write(root.join("jobs.rs"), include_str!("jobs.rs"))?;
        fs::write(root.join("clang.rs"), include_str!("clang.rs"))?;
        // Before the statistics are reset: a copy counts nothing of its own.
        let copies = play.map_or_else(Default::default, |play| {
            llvm::play_leaf_copies(
                &ranges,
                &emission.compiled,
                &links,
                &summaries,
                cost,
                wii,
                play,
                &layout,
                tiers,
            )
        });
        llvm::take_play_writeback_sites();
        llvm::take_play_inline_stats();
        llvm::take_play_pair_sites();
        llvm::take_play_page_pair_sites();
        llvm::take_play_quantized_pair_sites();
        llvm::take_play_precise_stats();
        llvm::take_play_rfi_sites();
        llvm::take_play_isync_sites();
        let place = |index| place(regions, emission, index);
        let modules = ranges.len()
            + usize::from(play.is_some())
            + usize::from(play.is_some() && tiers.contains(&Tier::Compact));
        let summary = native::with_pool(modules, &place, |pool| {
            let write = |path: std::path::PathBuf, module: String| match pool {
                Some(pool) => {
                    pool.add(path, module);
                    Ok(())
                }
                None => fs::write(path, module),
            };
            if let Some(play) = play {
                write(
                    root.join("llvm/play_targets.ll"),
                    llvm::play_indirect_table(
                        &emission.compiled,
                        &summaries,
                        &links,
                        &layout,
                        play,
                    ),
                )?;
                if tiers.contains(&Tier::Compact) {
                    write(
                        root.join("llvm/play_compact.ll"),
                        llvm::compact_helpers(&layout, cost, wii, play),
                    )?;
                }
            }
            for (shard, range) in ranges.iter().enumerate() {
                for i in range.clone() {
                    for link in &mut links[i] {
                        link.same_shard = link.branch.is_some_and(|id| {
                            range.contains(&(((id >> emission.bits) - 1) as usize))
                        });
                    }
                }
                let module = llvm::shard_with_copies(
                    shard,
                    range.clone(),
                    &emission.compiled,
                    &links,
                    &summaries,
                    cost,
                    wii,
                    fast_float,
                    play,
                    &layout,
                    &copies,
                    tiers,
                );
                // Spec 05 section 6: code no recorded run reached is compiled without optimisation.
                let cold = if hot.is_none_or(|hot| hot[range.start]) {
                    ""
                } else {
                    "-cold"
                };
                write(root.join(format!("llvm/shard{shard:03}{cold}.ll")), module)?;
            }

            Ok(())
        })?;
        if let Some(summary) = summary {
            let bytes = serde_json::to_vec(&summary).map_err(io::Error::other)?;
            fs::write(root.join(native::SUMMARY), bytes)?;
        }
        if play_codegen {
            let (in_place, shared) = llvm::take_play_writeback_sites();
            eprintln!(
                "play v2 write-backs: {in_place} in place on direct returns, calls and tail transfers, {shared} through the shared cold write-back"
            );
            let [functions, fallbacks, reads, skipped] = llvm::take_play_precise_stats();
            eprintln!(
                "play v2 precise registers: {functions} functions ({fallbacks} emitted plainly), {reads} reads of clean registers from the machine, {skipped} register stores left out of write-backs"
            );
            let stores = llvm::take_play_pair_sites();
            eprintln!(
                "play v2 paired memory checks: {stores} stores test two watched blocks, without crossing tests"
            );
            let [inline_calls, copies] = llvm::take_play_inline_stats();
            eprintln!(
                "play v2 inlined leaves: {inline_calls} direct calls and tail transfers to leaves their callers inline, {copies} copies of such leaves in other shards"
            );
            let rfi_sites = llvm::take_play_rfi_sites();
            eprintln!(
                "play v2 rfi: {rfi_sites} rfi blocks of direct functions continue at their target through the table when dispatch would"
            );
            let isync_sites = llvm::take_play_isync_sites();
            eprintln!(
                "play v2 isync: {isync_sites} isync blocks of direct functions continue at the next instruction through the table when dispatch would"
            );
            let page_pairs = llvm::take_play_page_pair_sites();
            eprintln!(
                "play v2 paired page checks: {page_pairs} memory-group spans read two watched-page flags with one load"
            );
            let quantized_pairs = llvm::take_play_quantized_pair_sites();
            eprintln!(
                "play v2 paired quantized stores: {quantized_pairs} psq_st sites round both lanes of a wide register in one vector step"
            );
        }
    }
    let shards = ranges.len();
    let mut library = String::from(
        "use alchemii_runtime::{Machine, Region, RegionFn, Relocation, RuntimeTable};\n\n",
    );
    // The shard objects define these tables; `build.rs` links them into the executable.
    library.push_str("unsafe extern \"C\" {\n");
    for (shard, range) in ranges.iter().enumerate() {
        writeln!(
            library,
            "    static alchemii_shard{shard}_regions: [RegionFn; {}];",
            range.len()
        )
        .expect("writing to a String cannot fail");
    }
    writeln!(
        library,
        "}}\nstatic LAYOUT: &[u32] = &{:?};\nfn shards() -> [&'static [RegionFn]; {shards}] {{\n    alchemii_runtime::region_abi::check(LAYOUT);",
        layout.values()
    )
    .expect("writing to a String cannot fail");
    if let Some(play_lay) = play_layout {
        writeln!(
            library,
            "    alchemii_runtime::region_abi::check_play_layout({:?});",
            play_lay.values()
        )
        .expect("writing to a String cannot fail");
    } else if fast_float {
        let offsets = [true, false].map(alchemii_runtime::region_abi::paired_batch_count_offset);
        writeln!(
            library,
            "    alchemii_runtime::region_abi::check_paired_batch_counts({offsets:?});"
        )
        .expect("writing to a String cannot fail");
    }
    library.push_str(
        "    // SAFETY: Each table is an immutable array of this length in a shard object.\n    unsafe { [\n",
    );
    for shard in 0..shards {
        writeln!(library, "        &alchemii_shard{shard}_regions,")
            .expect("writing to a String cannot fail");
    }
    library.push_str("    ] }\n}\n");
    let entries_per_region = 1 << emission.bits;
    let mut boundary = vec![0; emission.compiled.len() * entries_per_region];
    for (index, region) in emission.compiled.iter().enumerate() {
        for (entry, block) in region.blocks.iter().enumerate() {
            if analysis::uses_block_body(block) {
                boundary[index * entries_per_region + entry] =
                    u8::try_from(block.insns.len()).expect("compiled block length fits in a byte");
            }
        }
    }
    fs::write(root.join("src/boundary.bin"), &boundary)?;
    // Spec 05c §4: a tiered build names its policy for the run report. Other builds emit
    // what they emitted before.
    let policy = emission.policy.map_or_else(String::new, |policy| {
        format!("\n        machine.play_tiers = Some({policy:?});")
    });
    writeln!(
        library,
        "fn step(machine: &mut Machine, id: u32, deadline: u64) {{\n    if machine.call_table.is_empty() {{{policy}\n        machine.init_call_table(&shards(), include_bytes!(\"boundary.bin\"));\n    }}\n    machine.run_regions(id, deadline);\n}}"
    )
    .expect("writing generated source to a string cannot fail");
    writeln!(
        library,
        "pub static TRANSLATED: RuntimeTable = RuntimeTable {{ version: {version}, regions: &["
    )
    .expect("writing to a String cannot fail");
    for (i, (region, entries)) in regions.iter().zip(&emission.entries).enumerate() {
        fs::write(root.join(format!("src/code{i}.bin")), region.bytes)?;
        let bytes: Vec<_> = entries.iter().flat_map(|id| id.to_be_bytes()).collect();
        fs::write(root.join(format!("src/entries{i}.bin")), bytes)?;
        writeln!(
            library,
            "    Region {{ module: {}, section: {}, address: {:?}, original: include_bytes!(\"code{i}.bin\"), entries: include_bytes!(\"entries{i}.bin\"), unresolved_offset: {:?}, run: step, relocations: &[",
            region.module, region.section.index, region.section.address, region.unresolved
        )
        .expect("writing to a String cannot fail");
        for rel in &region.relocs {
            writeln!(
                library,
                "        Relocation {{ offset: {}, kind: {}, target_module: {}, target_section: {}, addend: {} }},",
                rel.offset, rel.kind, rel.target_module, rel.target_section, rel.addend
            )
            .expect("writing to a String cannot fail");
        }
        library.push_str("    ] },\n");
    }
    library.push_str("] };\n");
    if regions.iter().all(|r| r.relocs.is_empty()) {
        library = library.replace(
            "Region, RegionFn, Relocation, RuntimeTable",
            "Region, RegionFn, RuntimeTable",
        );
    }
    if warm_profile {
        library.push_str(
            r#"
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_warm_profile() {
    unsafe extern "C" { fn warm_direct_regions(); }
    // SAFETY: each target returns on the reserved depth before using machine state.
    unsafe { warm_direct_regions() }
}
"#,
        );
    }
    fs::write(root.join("src/lib.rs"), library)?;
    Ok(Tables {
        shards: ranges.iter().map(|range| range.len()).collect(),
        boundary,
    })
}

/// Direct-Wasm build script (spec 05g §2): link pre-emitted relocatable `.o` objects
/// directly without invoking `clang`.
const BUILD_SCRIPT_DIRECT_WASM: &str = r#"use std::{env, fs, path::Path};

fn main() {
    let source = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("wasm");
    let mut objects: Vec<_> = fs::read_dir(&source)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "o"))
        .collect();
    objects.sort();
    for object in &objects {
        println!("cargo:rustc-link-arg-bins={}", object.display());
    }
    println!("cargo:rerun-if-changed=wasm");
}
"#;

/// The generated crate's build script: compile each shard module with clang for the target,
/// a few at a time, and link the objects into the executable.
const BUILD_SCRIPT: &str = r#"mod clang;
#[allow(dead_code)] // The rule for Cargo's own jobs is not needed here.
mod jobs;

use std::{
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Once,
};

/// A client of Cargo's jobserver (the GNU make protocol): one byte read from the pipe is a
/// job token, and writing it back returns the token.
struct Tokens {
    read: fs::File,
    write: fs::File,
}

/// A token held until dropped.
struct Token<'a>(&'a Tokens, u8);

impl Tokens {
    /// Opens the jobserver Cargo passed, or says why it cannot.
    fn from_cargo() -> Result<Tokens, String> {
        let flags = env::var("CARGO_MAKEFLAGS").map_err(|_| "CARGO_MAKEFLAGS is not set")?;
        let auth = flags
            .split_whitespace()
            .rev()
            .find_map(|flag| flag.strip_prefix("--jobserver-auth="))
            .ok_or("CARGO_MAKEFLAGS names no jobserver")?;
        Tokens::open(auth).map_err(|error| format!("jobserver {auth}: {error}"))
    }

    /// Opens `fifo:PATH`, or the inherited pipe descriptors `R,W`.
    #[cfg(unix)]
    fn open(auth: &str) -> io::Result<Tokens> {
        use std::os::unix::fs::FileTypeExt;
        let (read, write) = if let Some(path) = auth.strip_prefix("fifo:") {
            // Opening one end alone would wait for a process to open the other.
            let fifo = fs::OpenOptions::new().read(true).write(true).open(path)?;
            (fifo.try_clone()?, fifo)
        } else {
            let (read, write) = auth
                .split_once(',')
                .ok_or_else(|| io::Error::other("unknown form"))?;
            (inherited(read)?, inherited(write)?)
        };
        for end in [&read, &write] {
            if !end.metadata()?.file_type().is_fifo() {
                return Err(io::Error::other("not a pipe"));
            }
        }
        Ok(Tokens { read, write })
    }

    #[cfg(not(unix))]
    fn open(_auth: &str) -> io::Result<Tokens> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Waits for a token.
    fn take(&self) -> io::Result<Token<'_>> {
        let mut byte = [0];
        loop {
            match (&self.read).read(&mut byte) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(_) => return Ok(Token(self, byte[0])),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                // Some versions of make share a pipe that does not block. Its mode belongs
                // to every process that holds it, so wait here instead of changing it.
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => return Err(error),
            }
        }
    }
}

/// This process's own copy of a descriptor it inherited.
#[cfg(unix)]
fn inherited(descriptor: &str) -> io::Result<fs::File> {
    use std::os::fd::{BorrowedFd, RawFd};
    let descriptor: RawFd = descriptor.parse().map_err(io::Error::other)?;
    if descriptor < 0 {
        return Err(io::Error::other("disabled for this process"));
    }
    // SAFETY: the descriptor is not -1, and the borrow ends with this statement. Nothing in
    // this script closes a descriptor it did not open, and copying one that is not open fails.
    let copy = unsafe { BorrowedFd::borrow_raw(descriptor) }.try_clone_to_owned()?;
    Ok(copy.into())
}

impl Drop for Token<'_> {
    fn drop(&mut self) {
        let _ = (&self.0.write).write_all(&[self.1]);
    }
}

fn main() {
    let source = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("llvm");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let target = env::var("TARGET").unwrap();
    let modules = clang::files(&source, "ll").unwrap();
    // Cargo's job count, lowered to what fits in memory: clang takes more of it than rustc,
    // for which `alchemii build` sizes Cargo's jobs. CARGO_BUILD_JOBS chooses both counts.
    let cargo_jobs: Option<usize> = env::var("NUM_JOBS").ok().and_then(|jobs| jobs.parse().ok());
    let jobs = env::var("ALCHEMII_LLVM_JOBS")
        .ok()
        .and_then(|jobs| jobs.parse().ok())
        .unwrap_or_else(|| match cargo_jobs {
            Some(jobs) if env::var_os("CARGO_BUILD_JOBS").is_some() => jobs,
            Some(jobs) => jobs.min(jobs::clang_jobs()),
            None => jobs::clang_jobs(),
        })
        .max(1);
    // Share Cargo's job tokens: while Cargo still compiles the runtime, clang gets only the
    // jobs rustc leaves free, so the build never runs more than its job count at once.
    let (tokens, workers) = match Tokens::from_cargo() {
        // More workers than Cargo has jobs could never all get a token.
        Ok(tokens) => (Some(tokens), jobs.min(cargo_jobs.unwrap_or(jobs))),
        Err(error) => {
            println!(
                "cargo:warning=cannot share Cargo's job tokens ({error}); \
                 running up to {jobs} clang jobs beside rustc"
            );
            (None, jobs)
        }
    };
    let token_failure = Once::new();
    let with_token = |worker: usize, work: &mut dyn FnMut()| {
        // The build script holds one token of its own for the first worker.
        let token = match &tokens {
            Some(tokens) if worker > 0 => tokens.take().map(Some),
            _ => Ok(None),
        };
        match token {
            Ok(_token) => work(),
            // The first worker needs no token, so the build still finishes.
            Err(error) => token_failure.call_once(|| {
                println!(
                    "cargo:warning=cannot take a job token from Cargo ({error}); \
                     running fewer clang jobs"
                );
            }),
        }
    };
    let objects = clang::compile(&clang::path(), &target, &modules, &out, workers, &with_token)
        .unwrap_or_else(|error| panic!("{error}"));
    for object in &objects {
        // Every binary of the crate: a binary that never reaches the tables drops them again.
        println!("cargo:rustc-link-arg-bins={}", object.display());
    }
    // Link with lld when it is installed: GNU ld takes about five times longer on these
    // objects. macOS keeps the system linker. Not a `-bins` line: those name only objects,
    // which the code size report reads back.
    if env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "linux") && clang::lld_installed() {
        println!("cargo:rustc-link-arg=-fuse-ld=lld");
    }
    println!("cargo:rerun-if-changed=llvm");
    for variable in ["ALCHEMII_CLANG", "ALCHEMII_LLVM_JOBS", "MACOSX_DEPLOYMENT_TARGET"] {
        println!("cargo:rerun-if-env-changed={variable}");
    }
}
"#;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Links {
    same_shard: bool,
    library_options: u8,
    branch: Option<u32>,
    branch_entry_offset: u32,
    fallthrough: Option<u32>,
    fallthrough_entry_offset: u32,
    /// A one-instruction call that starts a certified idle period.
    idle_call: bool,
    /// Length of that period, at the block that branches back to the call.
    idle_period: u8,
    /// This block may certify a return through ordinary RAM only.
    idle_leaf: bool,
}

fn mark_library_entries(
    regions: &[Region<'_>],
    entries: &[Vec<u32>],
    links: &mut [Vec<Links>],
    bits: u32,
    play: bool,
) {
    let first: u32 = 1 << bits;
    for (region, entries) in regions.iter().zip(entries) {
        let word = |slot: usize| {
            let offset = (slot as u32) * 4;
            let relocation = region.relocs.partition_point(|r| r.offset < offset);
            if region
                .relocs
                .get(relocation)
                .is_some_and(|r| r.offset < offset + 4)
            {
                return None;
            }
            Some(u32::from_be_bytes(
                region.bytes.get(slot * 4..slot * 4 + 4)?.try_into().ok()?,
            ))
        };
        for (slot, options) in alchemii_runtime::library_entry_candidates(
            region.section.address.unwrap_or(0),
            entries.len(),
            word,
            entries
                .iter()
                .enumerate()
                .filter_map(|(slot, &id)| (id >= first).then_some(slot)),
            !play,
        ) {
            let id = entries[slot];
            links[((id >> bits) - 1) as usize][(id & (first - 1)) as usize].library_options |=
                options;
        }
    }
}

fn leaf_waits(compiled: &[&CompiledRegion], links: &mut [Vec<Links>], bits: u32) {
    for (index, region) in compiled.iter().enumerate() {
        for &(head, tail) in &region.loops {
            let (head, tail) = (usize::from(head), usize::from(tail));
            let (call, back) = (&region.blocks[head], &region.blocks[tail]);
            if !call.fast
                || call.fallthrough_target.map(usize::from) != Some(tail)
                || back.offset != call.offset + 4
                || back.branch_target.map(usize::from) != Some(head)
            {
                continue;
            }
            let [ins] = call.insns.as_slice() else {
                continue;
            };
            if !matches!(ins.op, Op::Branch(b) if b.link && b.options & 20 == 20
                && matches!(b.target, Target::Relative(delta) if delta != 4))
            {
                continue;
            }
            let Some(id) = links[index][head].branch else {
                continue;
            };
            let callee = ((id >> bits) - 1) as usize;
            let entry = (id & ((1 << bits) - 1)) as usize;
            let leaf = &compiled[callee].blocks[entry];
            if analysis::leaf_wait(leaf, back) {
                links[index][head].idle_call = true;
                links[index][tail].idle_period = (1 + leaf.insns.len() + back.insns.len()) as u8;
                links[callee][entry].idle_leaf = true;
            }
        }
    }
}

fn region_links(compiled: &[&CompiledRegion], entries: &[Vec<u32>], bits: u32) -> Vec<Vec<Links>> {
    let mut branch_links: Vec<Vec<(bool, Option<u32>)>> = compiled
        .iter()
        .map(|r| vec![(false, None); r.blocks.len()])
        .collect();
    let mut fallthrough_links: Vec<Vec<(bool, Option<u32>)>> = compiled
        .iter()
        .map(|r| vec![(false, None); r.blocks.len()])
        .collect();
    let block_mask = (1u32 << bits) - 1;
    for entries in entries {
        for (slot, &entry) in entries.iter().enumerate() {
            if entry < (1u32 << bits) {
                continue;
            }
            let r_idx = ((entry >> bits) - 1) as usize;
            let b_idx = (entry & block_mask) as usize;
            let block = &compiled[r_idx].blocks[b_idx];

            let next_id = entries
                .get(slot + block.insns.len())
                .copied()
                .filter(|&id| id >= (1u32 << bits));
            let (seen, link) = &mut fallthrough_links[r_idx][b_idx];
            if !*seen {
                *seen = true;
                *link = next_id;
            } else if *link != next_id {
                *link = None;
            }

            let Some(last) = block.insns.last() else {
                continue;
            };
            let Op::Branch(branch) = last.op else {
                continue;
            };
            let Target::Relative(delta) = branch.target else {
                continue;
            };
            let branch_slot = slot + block.insns.len() - 1;
            let linked = branch_slot
                .checked_add_signed(delta as isize / 4)
                .and_then(|slot| entries.get(slot).copied())
                .filter(|&id| id >= (1u32 << bits));
            let (seen, link) = &mut branch_links[r_idx][b_idx];
            if !*seen {
                *seen = true;
                *link = linked;
            } else if *link != linked {
                *link = None;
            }
        }
    }
    let mut links: Vec<Vec<Links>> = branch_links
        .into_iter()
        .zip(fallthrough_links)
        .map(|(bl, fl)| {
            bl.into_iter()
                .zip(fl)
                .map(|((_, branch), (_, fallthrough))| Links {
                    branch_entry_offset: branch.map_or(0, |id| {
                        compiled[((id >> bits) - 1) as usize].blocks[(id & block_mask) as usize]
                            .offset
                    }),
                    fallthrough_entry_offset: fallthrough.map_or(0, |id| {
                        compiled[((id >> bits) - 1) as usize].blocks[(id & block_mask) as usize]
                            .offset
                    }),
                    branch,
                    fallthrough,
                    ..Links::default()
                })
                .collect()
        })
        .collect();
    leaf_waits(compiled, &mut links, bits);
    links
}

#[cfg(all(test, unix))]
mod jobserver_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lift::{Instruction, RegionBlock};
    use alchemii_ppc::Branch;

    fn module(regions: &[CompiledRegion]) -> String {
        let compiled: Vec<_> = regions.iter().collect();
        let links: Vec<_> = regions
            .iter()
            .map(|region| vec![Links::default(); region.blocks.len()])
            .collect();
        let layout = alchemii_runtime::region_abi::layout();
        llvm::shard(
            0,
            0..regions.len(),
            &compiled,
            &links,
            &[],
            1,
            false,
            false,
            None,
            &layout,
        )
    }

    fn lowered(word: u32) -> Instruction {
        Instruction {
            word,
            op: alchemii_ppc::lower(word),
        }
    }

    #[test]
    fn a_library_hook_in_slot_63_uses_the_high_bit_of_the_entry_mask() {
        let region = CompiledRegion {
            blocks: (0..64)
                .map(|slot| RegionBlock {
                    offset: 4 * slot,
                    insns: vec![lowered(0x4e80_0020)], // blr
                    fast: true,
                    branch_target: None,
                    fallthrough_target: None,
                    split_branch: false,
                    split_fallthrough: false,
                })
                .collect(),
            loops: Vec::new(),
            span_bytes: 256,
        };
        let mut links = vec![Links::default(); 64];
        links[63].library_options = alchemii_runtime::LIBRARY_MEMORY;
        let ir = llvm::shard(
            0,
            0..1,
            &[&region],
            &[links],
            &[],
            1,
            false,
            true,
            Some(llvm::PlayConfig {
                play_lay: alchemii_runtime::region_abi::play_layout(),
            }),
            &alchemii_runtime::region_abi::layout(),
        );
        assert!(ir.contains("shl i64 1,"));
        assert!(
            ir.lines()
                .any(|line| line.contains("and i64") && line.ends_with("9223372036854775808"))
        );
    }

    #[test]
    fn a_later_library_entry_leaves_only_the_first_block_in_the_resume_table() {
        let region = CompiledRegion {
            blocks: (0..3)
                .map(|slot| RegionBlock {
                    offset: 4 * slot,
                    insns: vec![lowered(0x4e80_0020)], // blr
                    fast: true,
                    branch_target: None,
                    fallthrough_target: None,
                    split_branch: false,
                    split_fallthrough: false,
                })
                .collect(),
            loops: Vec::new(),
            span_bytes: 12,
        };
        let table = |library: Option<usize>| {
            let mut links = vec![Links::default(); 3];
            if let Some(slot) = library {
                links[slot].library_options = alchemii_runtime::LIBRARY_MEMORY;
            }
            let summary = summary::FuncSummary {
                direct_callable: true,
                ..Default::default()
            };
            llvm::play_indirect_table(
                &[&region],
                &[summary],
                &[links],
                &alchemii_runtime::region_abi::layout(),
                llvm::PlayConfig {
                    play_lay: alchemii_runtime::region_abi::play_layout(),
                },
            )
        };
        assert!(table(None).contains("constant [3 x i32] [i32 0, i32 4, i32 8]"));
        let later = table(Some(2));
        assert!(
            later.contains("@resume.offsets0 = private unnamed_addr constant [1 x i32] [i32 0]")
        );
        assert!(later.contains("@resume.blocks = private constant [2 x i32] [i32 0, i32 1]"));
        assert!(later.contains("@call.blocks = private constant [2 x i32] [i32 0, i32 1]"));
        // Dispatch offers a first block that is such an entry to the runtime's routine, so it
        // does not resume there. A looked-up call enters it, as a linked one does.
        let first = table(Some(0));
        assert!(first.contains("@resume.blocks = private constant [2 x i32] [i32 0, i32 0]"));
        assert!(first.contains("@call.blocks = private constant [2 x i32] [i32 0, i32 1]"));
    }

    #[test]
    fn exact_leaf_wait_requires_a_fixed_call_and_stable_registers() {
        let block = |offset, words: &[u32], branch_target, fallthrough_target| RegionBlock {
            split_branch: false,
            split_fallthrough: false,
            offset,
            insns: words.iter().copied().map(lowered).collect(),
            fast: true,
            branch_target,
            fallthrough_target,
        };
        let caller = CompiledRegion {
            blocks: vec![
                block(0, &[0x4800_0011], None, Some(1)), // bl +16
                block(4, &[0x2c03_0000, 0x4182_fff8], Some(0), None), // cmpwi r3,0; beq
            ],
            loops: vec![(0, 1)],
            span_bytes: 12,
        };
        let mut callee = CompiledRegion {
            blocks: vec![block(0, &[0x8064_0000, 0x4e80_0020], None, None)], // lwz r3,0(r4); blr
            loops: Vec::new(),
            span_bytes: 8,
        };
        let entries = vec![vec![32, 33, 2, 0, 64, 2]];
        let code = |callee: &CompiledRegion| {
            let regions = [&caller, callee];
            let links = region_links(&regions, &entries, crate::lift::REGION_BLOCK_BITS);
            llvm::shard(
                0,
                0..regions.len(),
                &regions,
                &links,
                &[],
                1,
                false,
                false,
                None,
                &alchemii_runtime::region_abi::layout(),
            )
        };
        let ir = code(&callee);
        assert!(ir.contains("call i32 @pprt_skip_idle_leaf("));
        assert!(ir.contains("phi i1 [ true, %ram"));
        callee.blocks[0].insns[0] = lowered(0x8063_0000); // lwz r3,0(r3) carries its address
        assert!(!code(&callee).contains("call i32 @pprt_skip_idle_leaf("));
        callee.blocks[0].insns[0] = lowered(0x9064_0000); // stw
        assert!(!code(&callee).contains("call i32 @pprt_skip_idle_leaf("));
    }

    #[test]
    fn emits_timed_mmio_poll_and_device_exit() {
        let regions: Vec<_> = [0x5000, 0x5006]
            .into_iter()
            .map(|offset| {
                // lis r3,0xcc00; lhz r3,offset(r3); andi. r0,r3,0x8000; bne -12
                let words = [0x3c60_cc00, 0xa063_0000 | offset, 0x7060_8000, 0x4082_fff4];
                CompiledRegion {
                    blocks: vec![RegionBlock {
                        split_branch: false,
                        split_fallthrough: false,
                        offset: 0,
                        insns: words.into_iter().map(lowered).collect(),
                        fast: true,
                        branch_target: Some(0),
                        fallthrough_target: None,
                    }],
                    loops: vec![(0, 0)],
                    span_bytes: 16,
                }
            })
            .collect();
        let ir = module(&regions);
        // The device read leaves the inline RAM path.
        assert_eq!(
            ir.matches("call i32 @pprt_load_slow(ptr %m, i32").count(),
            2
        );
        assert_eq!(ir.matches("call void @pprt_region_device_tail(").count(), 2);
        // Spec 05 section 9: the poll is a fast-mode idle period, on the back edge and when
        // it aborts.
        assert_eq!(ir.matches("call void @pprt_skip_fast_idle(").count(), 2);
        assert_eq!(ir.matches("call i32 @pprt_region_abort_idle(").count(), 2);
        // A one-load period also has an exact arm, reached only from the inline RAM load.
        assert_eq!(
            ir.matches("call void @pprt_skip_idle(ptr %m, i64 %deadline, i32 4)")
                .count(),
            2
        );
        assert_eq!(ir.matches("phi i1 [ true, %ram").count(), 2);
        assert!(
            ir.contains("@f1.idle0.widths = private unnamed_addr constant [32 x i8] [i8 2, i8 0")
        );
        assert!(
            ir.contains("@f2.idle0.sites = private unnamed_addr constant [32 x i8] [i8 1, i8 0")
        );
    }

    #[test]
    fn emits_special_register_blocks_without_the_generic_evaluator() {
        // mtspr GQR0,r4; mtspr SRR0,r4; mfspr r5,DSISR; mtmsr r4
        let words = [0x7c90_e3a6, 0x7c9a_03a6, 0x7cb2_02a6, 0x7c80_0124];
        let mut region = CompiledRegion {
            blocks: words
                .iter()
                .enumerate()
                .map(|(slot, &word)| RegionBlock {
                    split_branch: false,
                    split_fallthrough: false,
                    offset: slot as u32 * 4,
                    insns: vec![lowered(word)],
                    fast: slot == 3,
                    branch_target: None,
                    fallthrough_target: (slot < 3).then_some((slot + 1) as u8),
                })
                .collect(),
            loops: Vec::new(),
            span_bytes: 16,
        };
        let spr = |number: u32| {
            format!(
                "getelementptr inbounds i8, ptr %m, i64 {}",
                alchemii_runtime::region_abi::layout().spr + 4 * number
            )
        };
        let ir = module(std::slice::from_ref(&region));
        for number in [912, 26, 18] {
            assert!(ir.contains(&spr(number)), "spr {number}: {ir}");
        }
        // GQR0 keeps only its writable bits.
        assert!(ir.contains(", 1057439495"));
        assert!(ir.contains("call i32 @pprt_mtmsr_ee("));
        assert!(!ir.contains("call i32 @pprt_slow_instruction("));

        region.blocks[3].fast = false;
        let ir = module(&[region]);
        assert_eq!(ir.matches("call i32 @pprt_slow_instruction(").count(), 1);
    }

    #[test]
    fn relative_links_require_agreement_between_deduplicated_entries() {
        let entries = 1u32 << crate::lift::REGION_BLOCK_BITS;
        let branch = Instruction {
            word: 0x4800_0004,
            op: Op::Branch(Branch {
                target: Target::Relative(4),
                link: false,
                options: 20,
                condition: 0,
            }),
        };
        let noop = Instruction {
            word: 0x6000_0000,
            op: Op::Noop { supervisor: false },
        };
        let make_single = |ins: Instruction| CompiledRegion {
            blocks: vec![RegionBlock {
                split_branch: false,
                split_fallthrough: false,
                offset: 0,
                insns: vec![ins],
                fast: true,
                branch_target: None,
                fallthrough_target: None,
            }],
            loops: Vec::new(),
            span_bytes: 4,
        };
        let mut program = Program {
            region_bits: crate::lift::REGION_BLOCK_BITS,
            compiled: vec![
                make_single(branch),
                make_single(noop.clone()),
                make_single(noop),
            ],
            regions: vec![vec![entries, 2 * entries], vec![entries, 2 * entries]],
            stats: Default::default(),
        };
        assert_eq!(
            region_links(
                &program.compiled.iter().collect::<Vec<_>>(),
                &program.regions,
                program.region_bits
            )[0][0]
                .branch,
            Some(2 * entries)
        );
        program.regions[1][1] = 3 * entries;
        assert!(
            region_links(
                &program.compiled.iter().collect::<Vec<_>>(),
                &program.regions,
                program.region_bits
            )[0][0]
                .branch
                .is_none()
        );
        program.regions[1].pop();
        assert!(
            region_links(
                &program.compiled.iter().collect::<Vec<_>>(),
                &program.regions,
                program.region_bits
            )[0][0]
                .branch
                .is_none()
        );

        program.regions[1].push(2 * entries);
        let emission = Emission::new(&program, Some(&[true, false, true]), None);
        assert_eq!(
            emission.entries,
            [vec![entries, 2 * entries], vec![4 * entries, 5 * entries]]
        );
        assert_eq!(emission.hot, Some(vec![true, false, true, true, false]));
        let links = region_links(&emission.compiled, &emission.entries, emission.bits);
        assert_eq!(links[0][0].branch, Some(2 * entries));
        assert_eq!(links[3][0].branch, Some(5 * entries));
    }

    #[test]
    fn native_play_uses_fused_arithmetic() {
        // psq_l f1, 0(r3), 0, qr0; psq_l f2, 8(r3), 0, qr0; ps_msub f3, f1, f2, f1; psq_st f3, 16(r3), 0, qr0
        let words = [
            (56 << 26) | (1 << 21) | (3 << 16),
            (56 << 26) | (2 << 21) | (3 << 16) | 8,
            (4 << 26) | (3 << 21) | (1 << 16) | (1 << 11) | (2 << 6) | (28 << 1),
            (60 << 26) | (3 << 21) | (3 << 16) | 16,
        ];
        let region = CompiledRegion {
            blocks: vec![RegionBlock {
                split_branch: false,
                split_fallthrough: false,
                offset: 0,
                insns: words.into_iter().map(lowered).collect(),
                fast: true,
                branch_target: None,
                fallthrough_target: None,
            }],
            loops: Vec::new(),
            span_bytes: 16,
        };
        let compiled = [&region];
        let links = vec![vec![Links::default()]];
        let layout = alchemii_runtime::region_abi::layout();
        let play_lay = alchemii_runtime::region_abi::play_layout();

        let summaries = summary::analyze(&compiled, &links, false);
        let exact_ir = llvm::shard(
            0,
            0..1,
            &compiled,
            &links,
            &[],
            1,
            false,
            false,
            None,
            &layout,
        );
        assert!(!exact_ir.contains("play_bswap"));
        assert!(!exact_ir.contains("watched_pages"));

        let native_ir = llvm::shard(
            0,
            0..1,
            &compiled,
            &links,
            &summaries,
            1,
            false,
            true,
            Some(llvm::PlayConfig { play_lay }),
            &layout,
        );
        assert!(
            native_ir.contains("@llvm.fma.v2f32"),
            "native Play IR should use hardware FMA"
        );
    }

    /// Play v2 stores that miss RAM test for an in-place gather-port append before calling
    /// the runtime; ordinary Play and Exact code keep the plain runtime call.
    #[test]
    fn play_v2_stores_append_to_the_gather_port_in_place() {
        // stb r4, 0(r3); sth r4, 0(r3); stw r4, 0(r3); stfd f1, 0(r3); blr
        let words = [
            (38 << 26) | (4 << 21) | (3 << 16),
            (44 << 26) | (4 << 21) | (3 << 16),
            (36 << 26) | (4 << 21) | (3 << 16),
            (54 << 26) | (1 << 21) | (3 << 16),
            0x4e80_0020,
        ];
        let region = CompiledRegion {
            blocks: vec![RegionBlock {
                split_branch: false,
                split_fallthrough: false,
                offset: 0,
                insns: words.into_iter().map(lowered).collect(),
                fast: true,
                branch_target: None,
                fallthrough_target: None,
            }],
            loops: Vec::new(),
            span_bytes: 20,
        };
        let compiled = [&region];
        let links = vec![vec![Links::default()]];
        let layout = alchemii_runtime::region_abi::layout();
        let play = Some(llvm::PlayConfig {
            play_lay: alchemii_runtime::region_abi::play_layout(),
        });
        let summaries = summary::analyze(&compiled, &links, false);
        assert!(summaries[0].direct_callable);
        let ir = |summaries: &[_], play| {
            llvm::shard(
                0,
                0..1,
                &compiled,
                &links,
                summaries,
                1,
                false,
                true,
                play,
                &layout,
            )
        };
        let v2 = ir(&summaries, play);
        assert_eq!(v2.matches("call i32 @pprt_store_slow(").count(), 4);
        assert_eq!(
            v2.matches("add i8 ").count(),
            4,
            "one length update per store"
        );
        for width in [1, 2, 4, 8] {
            assert!(
                v2.lines()
                    .any(|line| line.contains("add i8 ") && line.ends_with(&format!(", {width}"))),
                "width {width}"
            );
        }
        assert_eq!(
            v2.matches("icmp ult i8 ").count(),
            4,
            "a store completing the block goes to the runtime"
        );
        for other in [ir(&[], play), ir(&[], None)] {
            assert_eq!(other.matches("call i32 @pprt_store_slow(").count(), 4);
            assert!(!other.contains("pgather"), "only Play v2 appends in place");
        }
    }

    /// Emit one Play v2 direct-callable region of `words` (one block) for native code.
    fn play_v2_ir(words: &[u32]) -> String {
        let region = CompiledRegion {
            blocks: vec![RegionBlock {
                split_branch: false,
                split_fallthrough: false,
                offset: 0,
                insns: words.iter().copied().map(lowered).collect(),
                fast: true,
                branch_target: None,
                fallthrough_target: None,
            }],
            loops: Vec::new(),
            span_bytes: 4 * words.len() as u32,
        };
        play_v2_region_ir(&region)
    }

    /// Emit one Play v2 direct-callable region for native code.
    fn play_v2_region_ir(region: &CompiledRegion) -> String {
        let compiled = [region];
        let links = vec![vec![Links::default(); region.blocks.len()]];
        let layout = alchemii_runtime::region_abi::layout();
        let play = Some(llvm::PlayConfig {
            play_lay: alchemii_runtime::region_abi::play_layout(),
        });
        let summaries = summary::analyze(&compiled, &links, false);
        assert!(summaries[0].direct_callable);
        llvm::shard(
            0,
            0..1,
            &compiled,
            &links,
            &summaries,
            1,
            false,
            true,
            play,
            &layout,
        )
    }

    /// Play v2 word loads and stores test the copy line or watched block they start in and
    /// the next one with one two-byte load, with no crossing test; byte accesses test one.
    #[test]
    fn play_word_stores_test_two_blocks_and_loads_skip_copy_lines() {
        let blr = 0x4e80_0020;
        let lines = |ir: &str| ir.matches("ptr %copy_lines, i64").count();
        // lwz r3, 0(r4)
        let ir = play_v2_ir(&[0x8064_0000, blr]);
        assert_eq!(
            ir.matches("load i16, ptr").count(),
            0,
            "Play loads skip pending-copy tests"
        );
        assert_eq!(lines(&ir), 0);
        assert!(
            !ir.contains("icmp ugt i32"),
            "no line crossing test is left"
        );
        // stw r3, 8(r4)
        let ir = play_v2_ir(&[0x9064_0008, blr]);
        assert_eq!(
            ir.matches("load i16, ptr").count(),
            1,
            "the word store tests two blocks"
        );
        assert!(
            !ir.contains("icmp ugt i32"),
            "no block crossing test is left"
        );
        // lbz r5, 1(r4): also skips the map
        let ir = play_v2_ir(&[0x88a4_0001, blr]);
        assert_eq!(ir.matches("load i16, ptr").count(), 0);
        assert_eq!(lines(&ir), 0);
    }

    /// Native Play v2 functions read registers they never write from the machine where they
    /// use them, and their aborts store only the locals the abort path may have written.
    #[test]
    fn play_v2_reads_clean_registers_from_the_machine() {
        // lfs f1, 0(r6), which may abort before r3's write; lwz r3, 0(r4); stw r5, 4(r4);
        // addi r3, r3, 1; blr
        let ir = play_v2_ir(&[
            0xc026_0000,
            0x8064_0000,
            0x90a4_0004,
            0x3863_0001,
            0x4e80_0020,
        ]);
        let function = &ir[ir.find("define i32 @alchemii_play_f1(").unwrap()..];
        let function = &function[..function.find("\n}\n").unwrap()];
        for clean in ["%r4", "%r5"] {
            assert!(
                !function.contains(&format!("load i32, ptr {clean}")),
                "{clean} is read from the machine"
            );
        }
        assert!(
            function.contains("load i32, ptr %r3"),
            "r3 is written, then read locally"
        );
        assert!(
            function.contains("%abort_dirty"),
            "aborts record what they store"
        );
        assert!(
            function.contains("store i32 poison, ptr %r3"),
            "an abort before r3's write gives it no value"
        );
    }

    /// `loose-copy-loads` drops the pending-copy test from single loads and load groups, and
    /// only from loads.
    #[test]
    fn loose_copy_loads_read_ram_without_the_copy_line_test() {
        let blr = 0x4e80_0020;
        let lines = |ir: &str| ir.matches("ptr %copy_lines, i64").count();
        // lwz r3, 0(r4)
        let single = [0x8064_0000, blr];
        assert_eq!(lines(&play_v2_ir(&single)), 0);
        // lwz r3, 0(r4); lwz r5, 4(r4): a hoisted group
        let group = [0x8064_0000, 0x80a4_0004, blr];
        assert_eq!(lines(&play_v2_ir(&group)), 0);
        // stw r3, 8(r4): the store still tests its watched blocks
        let store = play_v2_ir(&[0x9064_0008, blr]);
        assert_eq!(store.matches("load i16, ptr").count(), 1);
    }

    /// A small leaf called from another shard is copied into the caller's shard as an
    /// `available_externally` definition marked `alwaysinline`; its own shard defines it.
    #[test]
    fn play_v2_small_leaves_are_copied_into_calling_shards() {
        let block = |offset: u32, words: &[u32], fallthrough: Option<u8>| RegionBlock {
            split_branch: false,
            split_fallthrough: false,
            offset,
            insns: words.iter().copied().map(lowered).collect(),
            fast: true,
            branch_target: None,
            fallthrough_target: fallthrough,
        };
        // Caller: addi r3, r3, 1; bl leaf; blr. Leaf: addi r3, r3, 2; blr.
        let caller = CompiledRegion {
            blocks: vec![
                block(0, &[0x3863_0001, 0x4800_0009], Some(1)),
                block(8, &[0x4e80_0020], None),
            ],
            loops: Vec::new(),
            span_bytes: 12,
        };
        let leaf = CompiledRegion {
            blocks: vec![block(0, &[0x3863_0002, 0x4e80_0020], None)],
            loops: Vec::new(),
            span_bytes: 8,
        };
        let compiled = [&caller, &leaf];
        let leaf_id = 2u32 << crate::lift::PLAY_REGION_BLOCK_BITS;
        let links = vec![
            vec![
                Links {
                    branch: Some(leaf_id),
                    ..Links::default()
                },
                Links::default(),
            ],
            vec![Links::default()],
        ];
        let layout = alchemii_runtime::region_abi::layout();
        let play = llvm::PlayConfig {
            play_lay: alchemii_runtime::region_abi::play_layout(),
        };
        let summaries = summary::analyze(&compiled, &links, false);
        assert!(summaries[0].direct_callable && summaries[1].is_leaf);
        let ranges = [0..1, 1..2];
        let copies = llvm::play_leaf_copies(
            &ranges,
            &compiled,
            &links,
            &summaries,
            1,
            false,
            play,
            &layout,
            &[],
        );
        assert_eq!(copies.keys().copied().collect::<Vec<_>>(), [1]);
        let shard = |index: usize| {
            llvm::shard_with_copies(
                index,
                ranges[index].clone(),
                &compiled,
                &links,
                &summaries,
                1,
                false,
                true,
                Some(play),
                &layout,
                &copies,
                &[],
            )
        };
        let calling = shard(0);
        assert!(calling.contains("define available_externally i32 @alchemii_play_f2("));
        assert!(!calling.contains("declare i32 @alchemii_play_f2("));
        assert!(calling.contains("call i32 @alchemii_play_f2("));
        let owning = shard(1);
        let definition = owning
            .lines()
            .find(|line| line.starts_with("define i32 @alchemii_play_f2("))
            .expect("the leaf's shard defines it");
        assert!(definition.ends_with(" #2 {"), "{definition}");
        assert!(
            owning.contains("alchemii_shard1::f2"),
            "the trampoline stays in its shard"
        );
        assert!(!calling.contains("alchemii_shard0::f2"));
    }

    /// A caller (`addi r3,r3,1; bl leaf` | `addi r3,r3,2; blr`) and its leaf
    /// (`addi r3,r3,3; blr`), as one shard.
    fn play_v2_call_ir() -> String {
        let block = |offset: u32, words: &[u32], fallthrough: Option<u8>| RegionBlock {
            split_branch: false,
            split_fallthrough: false,
            offset,
            insns: words.iter().copied().map(lowered).collect(),
            fast: true,
            branch_target: None,
            fallthrough_target: fallthrough,
        };
        let caller = CompiledRegion {
            blocks: vec![
                block(0, &[0x3863_0001, 0x4800_0009], Some(1)),
                block(8, &[0x3863_0002, 0x4e80_0020], None),
            ],
            loops: Vec::new(),
            span_bytes: 16,
        };
        let leaf = CompiledRegion {
            blocks: vec![block(0, &[0x3863_0003, 0x4e80_0020], None)],
            loops: Vec::new(),
            span_bytes: 8,
        };
        let compiled = [&caller, &leaf];
        let links = vec![
            vec![
                Links {
                    branch: Some(2u32 << crate::lift::PLAY_REGION_BLOCK_BITS),
                    ..Links::default()
                },
                Links::default(),
            ],
            vec![Links::default()],
        ];
        let layout = alchemii_runtime::region_abi::layout();
        let play = Some(llvm::PlayConfig {
            play_lay: alchemii_runtime::region_abi::play_layout(),
        });
        let summaries = summary::analyze(&compiled, &links, false);
        assert!(summaries[0].direct_callable && summaries[1].is_leaf);
        llvm::shard(
            0,
            0..2,
            &compiled,
            &links,
            &summaries,
            1,
            false,
            true,
            play,
            &layout,
        )
    }

    /// The flags argument of each `pprt_play_block_service` call in `ir` (the last one).
    fn block_service_flags(ir: &str) -> Vec<u32> {
        ir.lines()
            .filter_map(|line| line.split("@pprt_play_block_service(").nth(1))
            .filter(|args| !args.starts_with("ptr, "))
            .map(|args| {
                let flags = args.rsplit(", i32 ").next().unwrap();
                let flags = flags.strip_suffix(')').unwrap_or_else(|| panic!("{args}"));
                flags.parse::<i32>().unwrap() as u32
            })
            .collect()
    }

    /// Every native block checks its budget, including the first block of a callee.
    #[test]
    fn play_v2_blocks_and_calls_service_their_budget_in_place() {
        let ir = play_v2_call_ir();
        let mut flags = block_service_flags(&ir);
        flags.sort_unstable();
        // Each block of both functions (two instructions each).
        assert_eq!(flags, [2 << 16, 2 << 16, 2 << 16], "{ir}");
        assert!(!ir.contains("pdc_svc"), "{ir}");
        assert!(!ir.contains("i32 3)\n"), "no block aborts for its budget");
        assert!(ir.contains("psvc_stay"));
    }

    #[test]
    fn play_v2_keeps_float_alignment_exceptions() {
        // lfs f1, 2(r3); stfd f1, 6(r3); blr
        let words = [0xc023_0002, 0xd823_0006, 0x4e80_0020];
        let aborts = |ir: &str| {
            ir.lines()
                .filter(|line| {
                    line.trim_start().starts_with("store i32") && line.ends_with("ptr %abort_info")
                })
                .count()
        };
        let ir = play_v2_ir(&words);
        // Two entry guards, two slow exits and an alignment guard per transfer.
        assert_eq!(aborts(&ir), 8, "{ir}");
    }

    /// A memory group reads the watched-page flags of its store span's first page and the
    /// next with one two-byte load.
    #[test]
    fn play_v2_store_groups_read_two_page_flags_with_one_load() {
        // stw r3, 8(r1); stw r4, 12(r1); blr
        let ir = play_v2_ir(&[0x9061_0008, 0x9081_000c, 0x4e80_0020]);
        let pages: Vec<&str> = ir
            .lines()
            .filter(|line| line.contains("ptr %watched_pages, i64"))
            .collect();
        assert_eq!(pages.len(), 1, "one page-table address for the group");
        let page = pages[0].split(" = ").next().unwrap().trim();
        assert!(
            ir.contains(&format!("load i16, ptr {page}, align 1")),
            "the two page flags come from one two-byte load"
        );
    }

    /// Leaving a region backward starts a service interval at the branch (`reset_cd`), and
    /// forward goes on with the one before. The distance decides it where the code has it;
    /// a target from LR or an absolute one is compared as the code runs. Where a call or
    /// branch then unwinds to dispatch, the same store has been made before.
    #[test]
    fn play_v2_branches_out_store_the_interval_origin_only_backward() {
        const ADDI: u32 = 0x3863_0001; // addi r3, r3, 1
        let accesses = |ir: &str| {
            let offset = alchemii_runtime::region_abi::play_layout().reset_cd;
            let slots: Vec<&str> = ir
                .lines()
                .filter(|line| line.ends_with(&format!(" ptr %m, i64 {offset}")))
                .map(|line| line.split(" = ").next().unwrap().trim())
                .collect();
            let count = |access: &str| {
                ir.lines()
                    .filter(|line| line.contains(access))
                    .filter(|line| slots.iter().any(|s| line.contains(&format!("ptr {s},"))))
                    .count()
            };
            (count("load i32"), count("store i32"))
        };
        for (name, branch, expected) in [
            ("b forward", 0x4800_0010, (0, 0)),
            ("b backward", 0x4bff_fff0, (0, 1)),
            ("b to itself", 0x4800_0000, (0, 1)),
            ("bl forward", 0x4800_0011, (0, 0)),
            ("bl backward", 0x4bff_fff1, (0, 1)),
            ("beq forward", 0x4182_0010, (0, 0)),
            ("beq backward", 0x4182_fff0, (0, 1)),
            ("ba", 0x4800_1002, (1, 1)),
            ("blr", 0x4e80_0020, (1, 1)),
        ] {
            assert_eq!(accesses(&play_v2_ir(&[ADDI, branch])), expected, "{name}");
        }
        // A loop inside the region: addi r3, r3, 1; cmpwi r3, 0; bne back; then blr.
        let block = |offset, words: &[u32], branch_target, fallthrough_target| RegionBlock {
            split_branch: false,
            split_fallthrough: false,
            offset,
            insns: words.iter().copied().map(lowered).collect(),
            fast: true,
            branch_target,
            fallthrough_target,
        };
        let region = CompiledRegion {
            blocks: vec![
                block(0, &[ADDI, 0x2c03_0000, 0x4082_fff8], Some(0), Some(1)),
                block(12, &[0x4e80_0020], None, None),
            ],
            loops: vec![(0, 0)],
            span_bytes: 16,
        };
        assert_eq!(accesses(&play_v2_region_ir(&region)), (1, 2), "loop");
    }

    /// `quiet-nan-widen` widens singles with `fpext` alone instead of the bit-exact helper.
    #[test]
    fn quiet_nan_widen_uses_the_host_conversion() {
        // lfs f1, 0(r3); blr: the write-back widens f1.
        let words = [0xc023_0000, 0x4e80_0020];
        let call = "call <2 x i64> @widen_pair(";
        let ir = play_v2_ir(&words);
        assert!(!ir.contains(call));
        assert!(ir.contains("fpext <2 x float>"));
    }

    /// `leaf-depth` drops the call-depth check from native leaves only.
    #[test]
    fn leaf_depth_skips_the_depth_check_in_native_leaves() {
        // addi r3, r3, 1; blr
        let leaf = [0x3863_0001, 0x4e80_0020];
        assert!(!play_v2_ir(&leaf).contains("depth_bail"));
    }

    /// A Play v2 region over 48 instructions writes its registers back in place on a direct
    /// return; its aborts still use the shared cold write-back.
    #[test]
    fn play_v2_long_regions_write_back_in_place_on_direct_returns() {
        // 50 times `addi r3, r3, 1`, then `blr`.
        let words: Vec<u32> = std::iter::repeat_n((14 << 26) | (3 << 21) | (3 << 16) | 1, 50)
            .chain([0x4e80_0020])
            .collect();
        let region = CompiledRegion {
            blocks: vec![RegionBlock {
                split_branch: false,
                split_fallthrough: false,
                offset: 0,
                insns: words.iter().copied().map(lowered).collect(),
                fast: true,
                branch_target: None,
                fallthrough_target: None,
            }],
            loops: Vec::new(),
            span_bytes: 4 * words.len() as u32,
        };
        let compiled = [&region];
        let links = vec![vec![Links::default()]];
        let layout = alchemii_runtime::region_abi::layout();
        let play = Some(llvm::PlayConfig {
            play_lay: alchemii_runtime::region_abi::play_layout(),
        });
        let summaries = summary::analyze(&compiled, &links, false);
        assert!(summaries[0].direct_callable);
        assert!(summaries[0].insn_count > 48);
        let ir = llvm::shard(
            0,
            0..1,
            &compiled,
            &links,
            &summaries,
            1,
            false,
            true,
            play,
            &layout,
        );
        let lines: Vec<&str> = ir.lines().collect();
        let compare = lines
            .iter()
            .position(|line| line.contains("icmp eq i32") && line.contains("%expected_lr"))
            .expect("the direct return checks LR");
        let start = lines[..compare]
            .iter()
            .rposition(|line| line.ends_with(':'))
            .expect("the return block has a label");
        let path = &lines[start..compare];
        assert!(
            path.iter().all(|line| !line.contains("@play_flush_1(")),
            "no shared write-back on the return path"
        );
        assert!(
            path.iter().any(|line| line.contains("store i32")),
            "r3 is stored in place before the return"
        );
        assert!(
            ir.contains("call fastcc void @play_flush_1("),
            "aborts keep the shared write-back"
        );
    }
}
