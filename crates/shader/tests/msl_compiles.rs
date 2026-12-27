//! Every generated Metal Shading Language module compiles with the Metal compiler, and its
//! entry points exist, for random GX state across every variant, the utility passes and the
//! native feature variants.
#![cfg(target_os = "macos")]
#![cfg_attr(test, allow(clippy::unwrap_used))]

mod common;

use common::Random;
use alchemii_shader::{
    EfbOutput, Key, ModuleOptions, NativeFeatures, Utility, VertexInputs, efb_msl,
    enhanced_efb_msl, general_msl, msl, msl_with_features, trimmed_efb_msl, utility_msl,
    vertex_inputs, writes_frag_depth,
};
use std::collections::HashSet;
use std::fs;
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

const SWIFT_CHECKER: &str = r#"import Metal
import Foundation

guard let device = MTLCreateSystemDefaultDevice() else {
    print("error: no Metal device available (MTLCreateSystemDefaultDevice returned nil)")
    exit(1)
}
var failures = 0
var checked = 0
// The Metal back end compiles with fast math off, so NaN checks behave as in WGSL.
let options = MTLCompileOptions()
options.mathMode = .safe
for path in CommandLine.arguments.dropFirst() {
    let source = try String(contentsOfFile: path, encoding: .utf8)
    let general = URL(fileURLWithPath: path).lastPathComponent.hasPrefix("general_")
    let entries = general
        ? ["vs_main", "fs_main", "fs_alpha", "fs_depth", "fs_alpha_depth", "fs_early", "fs_early_depth"]
        : ["vs_main", "fs_main"]
    do {
        let library = try device.makeLibrary(source: source, options: options)
        var missing = false
        for name in entries {
            if library.makeFunction(name: name) == nil {
                print("\(path): missing entry point \(name)")
                failures += 1
                missing = true
                break
            }
        }
        if missing { continue }
        checked += 1
    } catch {
        print("\(path): \(error)")
        failures += 1
    }
}
if failures > 0 {
    print("\(failures) module(s) failed")
    exit(1)
}
print("ok: \(checked) modules")
"#;

fn feature_modules(
    key: &Key,
    efb: EfbOutput,
    anisotropy: u8,
    anisotropic_maps: u8,
    multisampled: bool,
    replacements: bool,
) -> Vec<String> {
    let options = ModuleOptions {
        efb: EfbOutput {
            format: Some(1),
            ..efb
        },
        anisotropy,
        anisotropic_maps,
        multisampled,
        replacements,
        inputs: vertex_inputs(key),
    };
    let feature_options = [
        (
            NativeFeatures {
                dual_source: true,
                ..NativeFeatures::default()
            },
            options,
        ),
        (
            NativeFeatures {
                ordered_fetch: true,
                ..NativeFeatures::default()
            },
            options,
        ),
        (
            NativeFeatures {
                logic_op: 7,
                ..NativeFeatures::default()
            },
            options,
        ),
        (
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
    feature_options
        .into_iter()
        .map(|(features, options)| msl_with_features(key, options, features))
        .collect()
}

#[test]
fn generated_msl_compiles() {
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
            ("special_", msl(&key)),
            ("special_", efb_msl(&key, efb)),
            (
                "special_",
                enhanced_efb_msl(
                    &key,
                    efb,
                    anisotropy,
                    anisotropic_maps,
                    multisampled,
                    replacements,
                ),
            ),
            (
                "special_",
                trimmed_efb_msl(
                    &key,
                    efb,
                    anisotropy,
                    anisotropic_maps,
                    multisampled,
                    replacements,
                ),
            ),
        ];
        for (prefix, source) in variants {
            if seen.insert(source.clone()) {
                modules.push((prefix.to_owned(), source));
            }
        }

        if index == 0 {
            for source in feature_modules(
                &key,
                efb,
                anisotropy,
                anisotropic_maps,
                multisampled,
                replacements,
            ) {
                if seen.insert(source.clone()) {
                    modules.push(("special_".to_owned(), source));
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
            let source = msl_with_features(&no_depth_key, options, features);
            if seen.insert(source.clone()) {
                modules.push(("special_".to_owned(), source));
            }
        }
    }
    for multisampled in [false, true] {
        let source = general_msl(multisampled);
        if seen.insert(source.clone()) {
            modules.push((format!("general_{multisampled}_"), source));
        }
    }
    for kind in UTILITIES {
        let source = utility_msl(kind);
        if seen.insert(source.clone()) {
            modules.push((format!("utility_{kind:?}_"), source));
        }
    }
    assert!(modules.len() > 100, "expected over a hundred modules");

    let dir = std::env::temp_dir().join(format!("alchemii-msl-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    let checker = dir.join("check.swift");
    fs::write(&checker, SWIFT_CHECKER).expect("write checker");
    let mut paths = Vec::new();
    for (index, (prefix, source)) in modules.into_iter().enumerate() {
        let path = dir.join(format!("{prefix}{index:05}.metal"));
        fs::write(&path, source).expect("write module");
        paths.push(path);
    }
    let output = Command::new("swift")
        .arg(&checker)
        .args(&paths)
        .output()
        .expect("run swift");
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!(
            "Metal compilation failed for {} modules:\n{stdout}\n{stderr}",
            paths.len()
        );
    }
    let _ = fs::remove_dir_all(&dir);
    print!("{}", String::from_utf8_lossy(&output.stdout));
}
