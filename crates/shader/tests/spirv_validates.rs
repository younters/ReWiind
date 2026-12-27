//! Every generated SPIR-V module validates against Vulkan 1.1, the stage 5 gate's target, for
//! random GX state across every variant, the utility passes and the native feature variants.
#![cfg_attr(test, allow(clippy::unwrap_used))]

mod common;

use common::Random;
use alchemii_shader::{
    EfbOutput, Key, ModuleOptions, NativeFeatures, Utility, VertexInputs, efb_spirv,
    enhanced_efb_spirv, general_spirv, spirv, spirv_with_features, trimmed_efb_spirv,
    utility_spirv, vertex_inputs, writes_frag_depth,
};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const UTILITIES: [Utility; 17] = [
    Utility::Fill,
    Utility::ColourFill,
    Utility::Crop,
    Utility::Field,
    Utility::Join,
    Utility::Present,
    Utility::DisplayNearest,
    Utility::DisplaySharp,
    Utility::DisplaySpatial,
    Utility::DisplaySpatialPrepared,
    Utility::DisplayFlat,
    Utility::DisplayEasu,
    Utility::DisplayRcas,
    Utility::Weave,
    Utility::Copy,
    Utility::CopyMs,
    Utility::Overlay,
];

fn efb_output(random: &mut Random) -> EfbOutput {
    let bits = random.next();
    let optional = |value: u32, present: bool| present.then_some(value as u8);
    EfbOutput {
        format: optional(bits & 7, bits & 8 != 0),
        constant_alpha: bits & 16 != 0,
        truncate_depth: bits & 32 != 0,
        colour_from_depth: bits & 64 != 0,
        logic_constant: optional((bits >> 8) & 255, bits & 128 != 0),
        invert_source: bits & (1 << 16) != 0,
        ..EfbOutput::default()
    }
}

fn find_validator() -> Option<PathBuf> {
    let homebrew = PathBuf::from("/opt/homebrew/bin/spirv-val");
    if homebrew.is_file() {
        return Some(homebrew);
    }
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join("spirv-val"))
            .find(|candidate| candidate.is_file())
    })
}

#[test]
fn generated_spirv_validates() {
    let Some(validator) = find_validator() else {
        if std::env::var_os("ALCHEMII_SKIP_SPIRV_VAL").is_some_and(|value| value == "1") {
            println!(
                "note: spirv-val not found; skipping SPIR-V validation (ALCHEMII_SKIP_SPIRV_VAL=1)"
            );
            return;
        }
        panic!(
            "spirv-val not found at /opt/homebrew/bin/spirv-val or on PATH; \
             set ALCHEMII_SKIP_SPIRV_VAL=1 to skip SPIR-V validation"
        );
    };

    let mut random = Random(0x2545_f491);
    let mut seen = HashSet::new();
    let mut modules = Vec::new();
    for index in 0..60 {
        let bp: [u32; 256] = std::array::from_fn(|_| random.next());
        let read = |address: u8| bp[usize::from(address)];
        let numtex = random.next() % 12;
        let lod_free = random.next() as u8;
        let key = Key::new(&read, numtex).with_lod_free_maps(lod_free);

        let efb = efb_output(&mut random);
        let settings = random.next();
        let anisotropy = [1, 2, 4, 8, 16][(settings % 5) as usize];
        let anisotropic_maps = (settings >> 8) as u8;
        let multisampled = settings & 16 != 0;
        let replacements = settings & 32 != 0;

        let variants = [
            ("key_", spirv(&key)),
            ("efb_", efb_spirv(&key, efb)),
            (
                "enhanced_",
                enhanced_efb_spirv(
                    &key,
                    efb,
                    anisotropy,
                    anisotropic_maps,
                    multisampled,
                    replacements,
                ),
            ),
            (
                "trimmed_",
                trimmed_efb_spirv(
                    &key,
                    efb,
                    anisotropy,
                    anisotropic_maps,
                    multisampled,
                    replacements,
                ),
            ),
        ];
        for (prefix, words) in variants {
            if seen.insert(words.clone()) {
                modules.push((prefix.to_owned(), words));
            }
        }

        if index == 0 {
            let options = ModuleOptions {
                efb: EfbOutput {
                    format: Some(1),
                    ..efb
                },
                anisotropy,
                anisotropic_maps,
                multisampled,
                replacements,
                inputs: vertex_inputs(&key),
            };
            let feature_options = [
                (
                    "feature_dual_source_",
                    NativeFeatures {
                        dual_source: true,
                        ..NativeFeatures::default()
                    },
                    options,
                ),
                (
                    "feature_ordered_fetch_",
                    NativeFeatures {
                        ordered_fetch: true,
                        ..NativeFeatures::default()
                    },
                    options,
                ),
                (
                    "feature_logic_op_7_",
                    NativeFeatures {
                        logic_op: 7,
                        ..NativeFeatures::default()
                    },
                    options,
                ),
                (
                    "feature_logic_op_14_ordered_fetch_",
                    NativeFeatures {
                        logic_op: 14,
                        ordered_fetch: true,
                        ..NativeFeatures::default()
                    },
                    ModuleOptions {
                        multisampled: true,
                        inputs: VertexInputs::ALL,
                        ..options
                    },
                ),
            ];
            for (name, features, options) in feature_options {
                let words = spirv_with_features(&key, options, features);
                if seen.insert(words.clone()) {
                    modules.push((name.to_owned(), words));
                }
            }
            let mut no_depth_bp = bp;
            no_depth_bp[0x43] |= 1 << 6;
            let no_depth_key = Key::new(&|address| no_depth_bp[usize::from(address)], numtex);
            let no_depth_efb = EfbOutput {
                truncate_depth: false,
                colour_from_depth: false,
                ..efb
            };
            assert!(!writes_frag_depth(&no_depth_key, no_depth_efb));
            let options = ModuleOptions {
                efb: no_depth_efb,
                anisotropy,
                anisotropic_maps,
                multisampled,
                replacements,
                inputs: VertexInputs::ALL,
            };
            let features = NativeFeatures {
                early_tests: true,
                ..NativeFeatures::default()
            };
            let words = spirv_with_features(&no_depth_key, options, features);
            if seen.insert(words.clone()) {
                modules.push(("feature_early_tests_".to_owned(), words));
            }
        }
    }
    for multisampled in [false, true] {
        let words = general_spirv(multisampled);
        if seen.insert(words.clone()) {
            modules.push((format!("general_{multisampled}_"), words));
        }
    }
    for kind in UTILITIES {
        let words = utility_spirv(kind);
        if seen.insert(words.clone()) {
            modules.push((format!("utility_{kind:?}_"), words));
        }
    }
    assert!(modules.len() > 100, "expected over a hundred modules");

    let dir = std::env::temp_dir().join(format!("alchemii-spirv-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    let mut paths = Vec::new();
    for (index, (prefix, words)) in modules.into_iter().enumerate() {
        let path = dir.join(format!("{prefix}{index:05}.spv"));
        let mut bytes = Vec::with_capacity(words.len() * 4);
        for word in words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        fs::write(&path, bytes).expect("write module");
        paths.push(path);
    }

    let mut errors = Vec::new();
    for path in &paths {
        let output = Command::new(&validator)
            .arg("--target-env")
            .arg("vulkan1.1")
            .arg(path)
            .output()
            .expect("run spirv-val");
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            errors.push(format!(
                "{}:\n{stderr}{stdout}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ));
            if errors.len() >= 5 {
                break;
            }
        }
    }
    if !errors.is_empty() {
        let _ = fs::remove_dir_all(&dir);
        panic!(
            "SPIR-V validation failed for {} of {} modules:\n{}",
            errors.len(),
            paths.len(),
            errors.join("\n")
        );
    }
    let _ = fs::remove_dir_all(&dir);
    println!("ok: {} SPIR-V modules validated", paths.len());
}
