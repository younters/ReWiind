//! Cross-check of the SPIR-V emitter (stage 1, lane A) against this back end: for the 500 random
//! keys of `alchemii-shader`'s WGSL digest test, every variant module plus the general and
//! utility modules passes `spirv-val --target-env vulkan1.1` and builds a pipeline for each of
//! its fragment entry points through `create_pipeline` with its real binding list, with zero
//! validation messages. Runs only when `ALCHEMII_SHADER_XCHECK` names an output directory; it
//! writes `keys.bin` there (the inputs of every key, for the Zig emitter) and `rust.bin` (every
//! module, in order, each as a word count and its words) for a byte comparison with Zig.
#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use alchemii_gfx::{
    Backend, Binding, BindingType, CompareFunction, DepthState, Id, PipelineDesc, PipelineKind,
    ShaderCode, VertexAttribute, VertexFormat, VertexLayout,
};
use alchemii_shader::{
    EfbOutput, Key, Utility, efb_spirv, enhanced_efb_spirv, general_spirv, spirv,
    trimmed_efb_spirv, utility_spirv,
};
use alchemii_vulkan::device::Validation;
use alchemii_vulkan::{Device, Options, Vulkan};

struct Random(u32);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

fn efb_output(bits: u32) -> EfbOutput {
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

struct Module {
    label: String,
    words: Vec<u32>,
    bindings: Vec<Binding>,
    vertex: bool,
    samples: u32,
}

/// Entry points as (execution model, name).
fn entry_points(words: &[u32]) -> Vec<(u32, String)> {
    let mut entries = Vec::new();
    let mut at = 5;
    while at < words.len() {
        let (count, opcode) = ((words[at] >> 16) as usize, words[at] & 0xffff);
        if count == 0 {
            break;
        }
        if opcode == 15 {
            let bytes: Vec<u8> = words[at + 3..at + count]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect();
            let name = bytes.split(|&b| b == 0).next().unwrap();
            entries.push((words[at + 1], String::from_utf8_lossy(name).into_owned()));
        }
        at += count;
    }
    entries
}

fn texture(binding: u32, multisampled: bool) -> Binding {
    let mut b = Binding::image(binding);
    if let BindingType::Texture {
        multisampled: m, ..
    } = &mut b.ty
    {
        *m = multisampled;
    }
    b
}

fn uniform(binding: u32) -> Binding {
    Binding::new(binding, BindingType::Uniform { dynamic: false })
}

fn utility_bindings(kind: Utility) -> Vec<Binding> {
    let sampler = |binding| Binding::new(binding, BindingType::Sampler);
    match kind {
        Utility::Fill | Utility::ColourFill => vec![uniform(0)],
        Utility::Crop | Utility::Field => vec![texture(0, false), uniform(1)],
        Utility::Join => vec![texture(0, false), uniform(1), texture(2, false)],
        Utility::Present | Utility::Overlay => vec![texture(0, false), sampler(1)],
        Utility::DisplayNearest
        | Utility::DisplaySharp
        | Utility::DisplaySpatial
        | Utility::DisplaySpatialPrepared
        | Utility::DisplayEasu
        | Utility::DisplayRcas => {
            vec![texture(0, false), sampler(1), uniform(2)]
        }
        Utility::DisplayFlat => vec![texture(0, false)],
        Utility::Weave => vec![texture(0, false), sampler(1), texture(2, false)],
        Utility::Copy => Binding::copy(false),
        Utility::CopyMs => Binding::copy(true),
    }
}

/// The renderer's GX vertex layout for every input: position, two colours, eight coordinates.
fn gx_vertex() -> VertexLayout {
    let mut attributes = vec![VertexAttribute {
        format: VertexFormat::Float32x4,
        offset: 0,
        location: 0,
    }];
    let mut offset = 16;
    for location in 1..3 {
        attributes.push(VertexAttribute {
            format: VertexFormat::Float32x4,
            offset,
            location,
        });
        offset += 16;
    }
    for location in 3..11 {
        attributes.push(VertexAttribute {
            format: VertexFormat::Float32x3,
            offset,
            location,
        });
        offset += 12;
    }
    VertexLayout {
        stride: offset,
        attributes,
    }
}

fn modules(keys: &mut Vec<u8>) -> Vec<Module> {
    let mut out = Vec::new();
    let gx = |label: String, words: Vec<u32>, replacements: bool, multisampled: bool| Module {
        label,
        words,
        bindings: Binding::gx(replacements),
        vertex: true,
        samples: if multisampled { 4 } else { 1 },
    };
    let mut random = Random(0x2545_f491);
    for index in 0..500 {
        let bp: [u32; 256] = std::array::from_fn(|_| random.next());
        let read = |address: u8| bp[usize::from(address)];
        let numtex = random.next() % 12;
        let lod_free = random.next() as u8;
        let key = Key::new(&read, numtex).with_lod_free_maps(lod_free);
        let efb_bits = random.next();
        let efb = efb_output(efb_bits);
        let settings = random.next();
        // The digest test's uniform inputs: colours, constants, texture sizes and scale.
        for _ in 0..49 {
            random.next();
        }
        for word in bp
            .iter()
            .chain(&[numtex, u32::from(lod_free), efb_bits, settings])
        {
            keys.extend_from_slice(&word.to_le_bytes());
        }
        let anisotropy = [1, 2, 4, 8, 16][(settings % 5) as usize];
        let maps = (settings >> 8) as u8;
        let (ms, repl) = (settings & 16 != 0, settings & 32 != 0);
        out.push(gx(
            format!("key{index:04} spirv"),
            spirv(&key),
            false,
            false,
        ));
        out.push(gx(
            format!("key{index:04} efb"),
            efb_spirv(&key, efb),
            false,
            false,
        ));
        out.push(gx(
            format!("key{index:04} enhanced"),
            enhanced_efb_spirv(&key, efb, anisotropy, maps, ms, repl),
            repl,
            ms,
        ));
        out.push(gx(
            format!("key{index:04} trimmed"),
            trimmed_efb_spirv(&key, efb, anisotropy, maps, ms, repl),
            repl,
            ms,
        ));
    }
    for multisampled in [false, true] {
        out.push(gx(
            format!("general multisampled={multisampled}"),
            general_spirv(multisampled),
            false,
            multisampled,
        ));
    }
    for kind in [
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
    ] {
        out.push(Module {
            label: format!("utility {kind:?}"),
            words: utility_spirv(kind),
            bindings: utility_bindings(kind),
            vertex: false,
            samples: 1,
        });
    }
    out
}

fn spirv_val(path: &Path) -> Option<String> {
    let output = Command::new("spirv-val")
        .args(["--target-env", "vulkan1.1"])
        .arg(path)
        .output()
        .expect("run spirv-val");
    (!output.status.success()).then(|| {
        let text = String::from_utf8_lossy(&output.stderr).into_owned()
            + &String::from_utf8_lossy(&output.stdout);
        text.lines().next().unwrap_or("").to_owned()
    })
}

#[test]
fn emitter_modules_validate_and_build() {
    let Ok(directory) = std::env::var("ALCHEMII_SHADER_XCHECK") else {
        eprintln!("skipped: ALCHEMII_SHADER_XCHECK is not set");
        return;
    };
    let directory = Path::new(&directory);
    std::fs::create_dir_all(directory.join("spv")).unwrap();
    let mut keys = Vec::new();
    let modules = modules(&mut keys);
    std::fs::write(directory.join("keys.bin"), &keys).unwrap();
    let mut all = std::fs::File::create(directory.join("rust.bin")).unwrap();
    for module in &modules {
        all.write_all(&(module.words.len() as u32).to_le_bytes())
            .unwrap();
        for word in &module.words {
            all.write_all(&word.to_le_bytes()).unwrap();
        }
    }

    let options = Options {
        validation: Validation::Required,
        synchronization_validation: true,
        ..Options::default()
    };
    let device = Arc::new(Device::new(&options).expect("Vulkan device with validation"));
    let gpu = Vulkan::new(Arc::clone(&device));
    let mut failures = Vec::new();
    let mut seen: HashMap<Vec<u32>, String> = HashMap::new();
    let (mut unique, mut pipelines) = (0, 0);
    for module in &modules {
        if let Some(first) = seen.get(&module.words) {
            let _ = first;
            continue;
        }
        seen.insert(module.words.clone(), module.label.clone());
        unique += 1;
        let path = directory
            .join("spv")
            .join(format!("{}.spv", module.label.replace([' ', '='], "_")));
        let bytes: Vec<u8> = module.words.iter().flat_map(|w| w.to_le_bytes()).collect();
        std::fs::write(&path, bytes).unwrap();
        if let Some(error) = spirv_val(&path) {
            failures.push(format!("{}: spirv-val: {error}", module.label));
            continue;
        }
        let entries = entry_points(&module.words);
        let vertex = entries
            .iter()
            .find(|(model, _)| *model == 0)
            .map(|(_, name)| name.clone());
        let Some(vertex) = vertex else {
            failures.push(format!("{}: no vertex entry point", module.label));
            continue;
        };
        let shader = gpu.create_shader(ShaderCode::SpirV(&module.words));
        for (_, fragment) in entries.iter().filter(|(model, _)| *model == 4) {
            let before = device.validation_messages();
            let mut desc = PipelineDesc::new(
                PipelineKind::Gx,
                shader,
                &vertex,
                fragment,
                module.bindings.clone(),
            );
            desc.samples = module.samples;
            desc.depth = Some(DepthState {
                compare: CompareFunction::LessEqual,
                write: true,
            });
            desc.vertex = module.vertex.then(gx_vertex);
            let pipeline = gpu.create_pipeline(&desc);
            pipelines += 1;
            if pipeline.is_none() {
                failures.push(format!(
                    "{} {fragment}: create_pipeline failed",
                    module.label
                ));
            } else {
                gpu.release_pipeline(pipeline);
            }
            let after = device.validation_messages();
            if after != before {
                failures.push(format!(
                    "{} {fragment}: {} validation messages",
                    module.label,
                    after - before
                ));
            }
        }
        gpu.destroy_shader(shader);
        gpu.release_deferred();
    }
    gpu.poll(true);
    drop(gpu);
    eprintln!(
        "xcheck: {} modules, {unique} unique, {pipelines} pipelines, {} failures",
        modules.len(),
        failures.len()
    );
    for failure in failures.iter().take(40) {
        eprintln!("xcheck failure: {failure}");
    }
    assert!(failures.is_empty(), "{} failures", failures.len());
    assert_eq!(device.validation_messages(), 0);
}
