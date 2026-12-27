//! Executor check: gfx lists through the Vulkan back end with synchronization validation.
//! Two frames in flight, a pass with clears and a fill, an upload, a texture copy and colour and
//! depth read-backs. Skips without a Vulkan device with validation layers.
//!
//! `data/fill.spv` is built from `data/fill.vert` and `data/fill.frag` with
//! `glslangValidator -V --target-env vulkan1.1 -e vs_main|fs_main` and `spirv-link`; it stands
//! in for the emitter's fill shader until lane A's SPIR-V lands.

use std::sync::Arc;

use alchemii_gfx::{
    Aspect, Backend, Binding, CompareFunction, DepthState, Entry, Fill, Format, Id, List, PassDesc,
    PipelineDesc, PipelineKind, Read, ReadSlot, ReadState, Rect, Ring, Roles, ShaderCode, Start,
    Texture, TextureDesc, VertexAttribute, VertexFormat, VertexLayout,
};
use alchemii_vulkan::device::Validation;
use alchemii_vulkan::{Device, Error, Options, Vulkan};

const W: u32 = 64;
const H: u32 = 32;

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect()
}

fn read(texture: Texture, aspect: Aspect, slot: ReadSlot) -> Read {
    Read {
        texture,
        mip: 0,
        aspect,
        rect: Rect::sized(W, H),
        slot,
        offset: 0,
        bytes_per_row: 256,
    }
}

fn pixel(bytes: &[u8], x: u32, y: u32) -> [u8; 4] {
    let at = (y * 256 + x * 4) as usize;
    [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]
}

fn validated_device() -> Option<Arc<Device>> {
    let options = Options {
        validation: Validation::Required,
        synchronization_validation: true,
        ..Options::default()
    };
    match Device::new(&options) {
        Ok(device) => Some(Arc::new(device)),
        Err(Error::LoaderNotFound | Error::NoDevice | Error::ValidationUnavailable) => {
            eprintln!("skipped: no Vulkan device with validation layers");
            None
        }
        Err(error) => panic!("device: {error}"),
    }
}

#[test]
fn lists_run_with_sync_validation() {
    let Some(device) = validated_device() else {
        return;
    };
    let gpu = Vulkan::new(Arc::clone(&device));

    let colour = gpu.create_texture(&TextureDesc::new(
        W,
        H,
        Roles::TARGET | Roles::SAMPLED | Roles::COPY_SOURCE,
    ));
    let mut depth_desc = TextureDesc::new(W, H, Roles::TARGET | Roles::COPY_SOURCE);
    depth_desc.format = Format::Depth32f;
    let depth = gpu.create_texture(&depth_desc);
    let copy = gpu.create_texture(&TextureDesc::new(
        W,
        H,
        Roles::COPY_DEST | Roles::COPY_SOURCE | Roles::SAMPLED,
    ));
    let small = gpu.create_texture(&TextureDesc::new(4, 4, Roles::COPY_DEST | Roles::SAMPLED));
    assert!(![colour, depth, copy, small].contains(&Texture::NONE));

    let shader = gpu.create_shader(ShaderCode::SpirV(&words(include_bytes!("data/fill.spv"))));
    let mut desc = PipelineDesc::new(
        PipelineKind::Fill,
        shader,
        "vs_main",
        "fs_main",
        Binding::fill(),
    );
    desc.depth = Some(DepthState {
        compare: CompareFunction::Always,
        write: true,
    });
    let fill = gpu.create_pipeline(&desc);
    assert!(!fill.is_none());
    gpu.destroy_shader(shader);

    let colour_slot = gpu.create_read_slot(256 * H);
    let depth_slot = gpu.create_read_slot(256 * H);
    let red = [
        1.0f32.to_bits(),
        0,
        0,
        1.0f32.to_bits(),
        0.25f32.to_bits(),
        0,
        0,
        0,
    ];

    // List 1: clear both, fill a block, upload a small texture.
    let mut list = List::new();
    let mut pass = PassDesc::load(colour, depth);
    pass.colour_start = Start::Clear;
    pass.clear_colour = [0.2, 0.4, 0.6, 1.0];
    pass.depth_start = Start::Clear;
    pass.clear_depth = 0.5;
    list.pass(pass);
    list.fill(Fill {
        rect: Rect {
            x: 8,
            y: 4,
            width: 16,
            height: 8,
        },
        pipeline: fill,
        depth: DepthState::default(),
        params: red,
    });
    list.end_pass();
    let span = gpu.reserve(&mut list, Ring::Upload, 64, 4);
    gpu.span_mut(&mut list, span).fill(0x7f);
    list.upload(small, 0, Rect::sized(4, 4), span, 16);
    let first = gpu.submit(&list);

    // List 2 (the other frame): load, copy the EFB, read colour of the copy and depth.
    list.clear();
    list.pass(PassDesc::load(colour, depth));
    list.end_pass();
    list.copy_texture(colour, 0, copy, 0, W, H);
    list.read(read(copy, Aspect::All, colour_slot));
    list.read(read(depth, Aspect::Depth, depth_slot));
    let second = gpu.submit(&list);
    assert_eq!(second, first + 1);
    assert_eq!(gpu.read_state(colour_slot), ReadState::Pending);
    let woken = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = std::rc::Rc::clone(&woken);
    gpu.on_read(colour_slot, Box::new(move || flag.set(true)));
    gpu.wait(second);
    assert!(woken.get(), "the read waiter did not run");
    assert_eq!(gpu.read_state(colour_slot), ReadState::Ready);

    let bytes = gpu.read_with(colour_slot, <[u8]>::to_vec);
    assert_eq!(pixel(&bytes, 0, 0), [51, 102, 153, 255]);
    assert_eq!(pixel(&bytes, 8, 4), [255, 0, 0, 255]);
    assert_eq!(pixel(&bytes, 23, 11), [255, 0, 0, 255]);
    assert_eq!(pixel(&bytes, 24, 11), [51, 102, 153, 255]);
    let depths = gpu.take_read(depth_slot);
    let depth_at = |x: u32, y: u32| f32::from_le_bytes(pixel(&depths, x, y));
    assert_eq!(depth_at(0, 0), 0.5);
    assert_eq!(depth_at(10, 5), 0.25);

    // A third list reuses the first frame after waiting for it, and releases objects.
    list.clear();
    list.read(read(colour, Aspect::All, colour_slot));
    list.destroy(small);
    let third = gpu.submit(&list);
    gpu.release_texture(copy, true);
    gpu.release_pipeline(fill);
    gpu.release_deferred();
    gpu.wait(third);
    assert_eq!(
        gpu.read_with(colour_slot, |bytes| pixel(bytes, 9, 5)),
        [255, 0, 0, 255]
    );

    gpu.poll(true);
    drop(gpu);
    assert_eq!(
        device.validation_messages(),
        0,
        "validation reported problems"
    );
}

/// Modules from the Zig emitter (`scripts/zig-vulkan-smoke.py` on zig/port writes them to
/// `target/zig-vulkan/spv`): the GX smoke module draws with a dynamic uniform block and a vertex
/// buffer, and the EFB-copy module takes its four specialization constants. Runs only when
/// `ALCHEMII_SPIRV_DIR` names that directory; stands in until lane A's emitter lands.
#[test]
fn emitter_modules_build_and_draw() {
    let Ok(directory) = std::env::var("ALCHEMII_SPIRV_DIR") else {
        eprintln!("skipped: ALCHEMII_SPIRV_DIR is not set");
        return;
    };
    let module = |name: &str| {
        words(&std::fs::read(format!("{directory}/{name}.spv")).expect("emitter module"))
    };
    let Some(device) = validated_device() else {
        return;
    };
    let gpu = Vulkan::new(Arc::clone(&device));

    let gx_words = module("production");
    let gx_shader = gpu.create_shader(ShaderCode::SpirV(&gx_words));
    let mut desc = PipelineDesc::new(
        PipelineKind::Gx,
        gx_shader,
        "vs_main",
        "fs_main",
        Binding::gx(false),
    );
    desc.vertex = Some(VertexLayout {
        stride: 16,
        attributes: vec![VertexAttribute {
            format: VertexFormat::Float32x4,
            offset: 0,
            location: 0,
        }],
    });
    let gx = gpu.create_pipeline(&desc);
    assert!(!gx.is_none(), "GX pipeline");

    let copy_words = module("scene7_spirv");
    let copy_shader = gpu.create_shader(ShaderCode::SpirV(&copy_words));
    let mut desc = PipelineDesc::new(PipelineKind::Copy, copy_shader, "vs", "fs", Binding::fill());
    desc.constants = vec![
        ("wide_copy".into(), 1.0),
        ("efb_scale".into(), 2.0),
        ("srgb".into(), 0.0),
        ("copy_count".into(), 1.0),
    ];
    let copy = gpu.create_pipeline(&desc);
    assert!(
        !copy.is_none(),
        "EFB copy pipeline with specialization constants"
    );
    gpu.destroy_shader(gx_shader);
    gpu.destroy_shader(copy_shader);

    let target = gpu.create_texture(&TextureDesc::new(W, H, Roles::TARGET | Roles::COPY_SOURCE));
    let slot = gpu.create_read_slot(256 * H);
    let mut list = List::new();
    let vertices = gpu.reserve(&mut list, Ring::Vertex, 48, 16);
    let corners: [[f32; 4]; 3] = [
        [-1.0, -1.0, 0.5, 1.0],
        [3.0, -1.0, 0.5, 1.0],
        [-1.0, 3.0, 0.5, 1.0],
    ];
    for (bytes, value) in gpu
        .span_mut(&mut list, vertices)
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(corners.as_flattened())
    {
        *bytes = value.to_le_bytes();
    }
    let uniforms = gpu.reserve(
        &mut list,
        Ring::Uniform,
        1024,
        gpu.limit(alchemii_gfx::Limit::UniformAlignment),
    );
    gpu.span_mut(&mut list, uniforms).fill(0);
    let mut pass = PassDesc::load(target, Texture::NONE);
    pass.colour_start = Start::Clear;
    list.pass(pass);
    list.pipeline(
        gx,
        DepthState {
            compare: CompareFunction::Always,
            write: false,
        },
    );
    list.bind(&[Entry::uniform(0, uniforms.chunk, 560)]);
    list.uniforms(uniforms.offset);
    list.geometry(vertices, 16, None, 0);
    list.draw(0, 3, false);
    list.end_pass();
    list.read(read(target, Aspect::All, slot));
    let serial = gpu.submit(&list);
    gpu.wait(serial);
    assert_eq!(gpu.read_state(slot), ReadState::Ready);

    gpu.release_pipeline(gx);
    gpu.release_pipeline(copy);
    gpu.release_texture(target, true);
    gpu.release_deferred();
    gpu.poll(true);
    drop(gpu);
    assert_eq!(
        device.validation_messages(),
        0,
        "validation reported problems"
    );
}
