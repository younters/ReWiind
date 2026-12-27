//! Lane A's MSL through the executor: for the 500 random keys of the WGSL digest test, every
//! variant (plain, EFB, enhanced, trimmed), the general modules and every utility module
//! compiles with safe math and builds each of its pipelines through `create_pipeline` with
//! its real binding list, inside a validation error scope that must stay clean.
//! Run with `MTL_DEBUG_LAYER=1`; failures name the module and give the first error.
#![cfg(target_os = "macos")]

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use alchemii_gfx::{
    Backend, Binding, BindingType, BlendComponent, BlendFactor, BlendOperation, BlendState,
    CompareFunction, DepthState, ErrorFilter, Format, Id, PipelineDesc, PipelineKind, ShaderCode,
    Status, VertexAttribute, VertexFormat, VertexLayout,
};
use alchemii_metal::{Device, Metal, Options};
use alchemii_shader::{
    EfbOutput, Key, Utility, VertexInputs, efb_msl, enhanced_efb_msl, general_msl, msl,
    trimmed_efb_msl, utility_msl, vertex_inputs,
};

const RANDOM_KEYS: usize = 500;
const GENERAL_ENTRIES: [&str; 6] = [
    "fs_main",
    "fs_alpha",
    "fs_depth",
    "fs_alpha_depth",
    "fs_early",
    "fs_early_depth",
];

/// The digest test's generator (xorshift32).
struct Random(u32);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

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

/// The interleaved stream the renderer feeds: position, then each colour, then each
/// coordinate the module reads, at locations 0, 1–2 and 3–10.
fn vertex_layout(inputs: VertexInputs) -> VertexLayout {
    let mut attributes = vec![VertexAttribute {
        format: VertexFormat::Float32x4,
        offset: 0,
        location: 0,
    }];
    let mut offset = 16;
    for index in 0..2 {
        if inputs.rasters & (1 << index) != 0 {
            attributes.push(VertexAttribute {
                format: VertexFormat::Float32x4,
                offset,
                location: 1 + index,
            });
            offset += 16;
        }
    }
    for index in 0..8 {
        if inputs.coords & (1 << index) != 0 {
            attributes.push(VertexAttribute {
                format: VertexFormat::Float32x3,
                offset,
                location: 3 + index,
            });
            offset += 12;
        }
    }
    VertexLayout {
        stride: offset,
        attributes,
    }
}

struct Module {
    label: String,
    source: String,
    pipelines: Vec<PipelineDesc>,
}

fn gx_desc(
    entry: &str,
    inputs: VertexInputs,
    multisampled: bool,
    replacements: bool,
) -> PipelineDesc {
    let mut desc = PipelineDesc::new(
        PipelineKind::Gx,
        Default::default(),
        "vs_main",
        entry,
        Binding::gx(replacements),
    );
    desc.samples = if multisampled { 4 } else { 1 };
    desc.depth = Some(DepthState {
        compare: CompareFunction::LessEqual,
        write: true,
    });
    desc.vertex = Some(vertex_layout(inputs));
    desc
}

fn gx_module(label: String, source: String, inputs: VertexInputs, ms: bool, rep: bool) -> Module {
    Module {
        label,
        source,
        pipelines: vec![gx_desc("fs_main", inputs, ms, rep)],
    }
}

fn utility_module(kind: Utility) -> Module {
    let uniform = |binding| Binding::new(binding, BindingType::Uniform { dynamic: false });
    let (pipeline_kind, bindings, format, depth) = match kind {
        Utility::Fill | Utility::ColourFill => (
            PipelineKind::Fill,
            Binding::fill(),
            Format::Rgba8,
            Some(DepthState {
                compare: CompareFunction::Always,
                write: kind == Utility::Fill,
            }),
        ),
        Utility::Copy => (
            PipelineKind::Copy,
            Binding::copy(false),
            Format::Rgba8,
            None,
        ),
        Utility::CopyMs => (PipelineKind::Copy, Binding::copy(true), Format::Rgba8, None),
        Utility::Crop | Utility::Field => (
            PipelineKind::Blit,
            vec![Binding::image(0), uniform(1)],
            Format::Rgba8,
            None,
        ),
        Utility::Join => (
            PipelineKind::Blit,
            vec![Binding::image(0), uniform(1), Binding::image(2)],
            Format::Rgba8,
            None,
        ),
        Utility::Present | Utility::Overlay => (
            PipelineKind::Blit,
            vec![Binding::image(0), Binding::new(1, BindingType::Sampler)],
            Format::Bgra8,
            None,
        ),
        Utility::DisplayNearest
        | Utility::DisplaySharp
        | Utility::DisplaySpatial
        | Utility::DisplaySpatialPrepared
        | Utility::DisplayEasu
        | Utility::DisplayRcas => (
            PipelineKind::Blit,
            vec![
                Binding::image(0),
                Binding::new(1, BindingType::Sampler),
                uniform(2),
            ],
            Format::Bgra8,
            None,
        ),
        Utility::DisplayFlat => (
            PipelineKind::Blit,
            vec![Binding::image(0)],
            Format::Rgba8,
            None,
        ),
        Utility::Weave => (
            PipelineKind::Blit,
            vec![
                Binding::image(0),
                Binding::new(1, BindingType::Sampler),
                Binding::image(2),
            ],
            Format::Bgra8,
            None,
        ),
    };
    let mut desc = PipelineDesc::new(
        pipeline_kind,
        Default::default(),
        "vs_main",
        "fs_main",
        bindings,
    );
    desc.format = format;
    desc.depth = depth;
    if kind == Utility::Overlay {
        let over = BlendComponent {
            src_factor: BlendFactor::SrcAlpha,
            dst_factor: BlendFactor::OneMinusSrcAlpha,
            operation: BlendOperation::Add,
        };
        desc.blend = Some(BlendState {
            color: over,
            alpha: over,
        });
    }
    Module {
        label: format!("utility {kind:?}"),
        source: utility_msl(kind),
        pipelines: vec![desc],
    }
}

fn modules() -> Vec<Module> {
    let mut modules = Vec::new();
    let mut random = Random(0x2545_f491);
    for index in 0..RANDOM_KEYS {
        let bp: [u32; 256] = std::array::from_fn(|_| random.next());
        let read = |address: u8| bp[usize::from(address)];
        let numtex = random.next() % 12;
        let lod_free = random.next() as u8;
        let key = Key::new(&read, numtex).with_lod_free_maps(lod_free);
        let efb = efb_output(&mut random);
        let settings = random.next();
        let anisotropy = [1, 2, 4, 8, 16][(settings % 5) as usize];
        let maps = (settings >> 8) as u8;
        let (ms, rep) = (settings & 16 != 0, settings & 32 != 0);
        let trimmed = vertex_inputs(&key);
        let all = VertexInputs::ALL;
        let label = |what: &str| format!("key{index:04} {what}");
        modules.push(gx_module(label("msl"), msl(&key), all, false, false));
        modules.push(gx_module(
            label("efb"),
            efb_msl(&key, efb),
            all,
            false,
            false,
        ));
        let enhanced = enhanced_efb_msl(&key, efb, anisotropy, maps, ms, rep);
        modules.push(gx_module(label("enhanced"), enhanced, all, ms, rep));
        let source = trimmed_efb_msl(&key, efb, anisotropy, maps, ms, rep);
        modules.push(gx_module(label("trimmed"), source, trimmed, ms, rep));
    }
    for ms in [false, true] {
        modules.push(Module {
            label: format!("general multisampled={ms}"),
            source: general_msl(ms),
            pipelines: GENERAL_ENTRIES
                .iter()
                .map(|entry| gx_desc(entry, VertexInputs::ALL, ms, false))
                .collect(),
        });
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
        modules.push(utility_module(kind));
    }
    modules
}

#[test]
fn emitted_msl_builds_pipelines() {
    let Some(device) = Device::new() else {
        eprintln!("no Metal device; skipped");
        return;
    };
    let gpu = Metal::new(device, Options::new(8, 8)).expect("executor");
    let mut seen = HashSet::new();
    let (mut checked, mut pipelines) = (0, 0);
    let mut failures = Vec::new();
    for module in modules() {
        if !seen.insert(module.source.clone()) {
            continue;
        }
        checked += 1;
        let outcome = Rc::new(RefCell::new(None));
        gpu.push_error_scope(ErrorFilter::Validation);
        let shader = gpu.create_shader(ShaderCode::Text(&module.source));
        if !shader.is_none() {
            for mut desc in module.pipelines {
                desc.shader = shader;
                let id = gpu.create_pipeline(&desc);
                pipelines += 1;
                gpu.release_pipeline(id);
            }
            gpu.destroy_shader(shader);
        }
        let sink = outcome.clone();
        gpu.pop_error_scope(Box::new(move |s| *sink.borrow_mut() = Some(s)));
        gpu.poll(true);
        let settled = outcome.borrow_mut().take().expect("error scope settled");
        if settled.status != Status::Ok {
            let first = settled
                .message
                .lines()
                .find(|l| l.contains("error"))
                .unwrap_or(settled.message.lines().next().unwrap_or_default());
            failures.push(format!("{}: {:?}: {first}", module.label, settled.status));
        }
    }
    // Negative control: a module that cannot compile must fail its scope.
    let outcome = Rc::new(RefCell::new(None));
    gpu.push_error_scope(ErrorFilter::Validation);
    let broken = gpu.create_shader(ShaderCode::Text("fragment float4 fs_main( {"));
    assert!(broken.is_none(), "a broken module compiled");
    let sink = outcome.clone();
    gpu.pop_error_scope(Box::new(move |s| *sink.borrow_mut() = Some(s)));
    gpu.poll(true);
    let settled = outcome.borrow_mut().take().expect("error scope settled");
    assert_eq!(settled.status, Status::Validation, "{}", settled.message);
    gpu.release_deferred();
    eprintln!(
        "{checked} modules, {pipelines} pipelines, {} failures",
        failures.len()
    );
    assert!(
        failures.is_empty(),
        "MSL failures:\n{}",
        failures.join("\n")
    );
}
