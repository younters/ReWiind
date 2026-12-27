//! The executor through `alchemii_gfx::Backend`: one list with an upload, a pass that starts
//! cleared, a fill, a GX-convention draw (uniform at 0, texture 1, sampler 9, indexed
//! geometry from the rings) under a scissor, an EFB copy, a texture copy and reads; then a
//! list that presents to the offscreen surface. Every expected byte is exact.
#![cfg(target_os = "macos")]

use std::cell::Cell;
use std::rc::Rc;

use alchemii_gfx::{
    Aspect, Backend, Binding, CompareFunction, Copy, DepthState, Entry, ErrorFilter, Fill, Format,
    List, PassDesc, Pipeline, PipelineDesc, PipelineKind, Present, Read, ReadState, Rect, Ring,
    Roles, SamplerDesc, ShaderCode, Start, Status, Texture, TextureDesc, VertexAttribute,
    VertexFormat, VertexLayout,
};
use alchemii_metal::{Device, Metal, Options};

const SHADERS: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct Out { float4 position [[position]]; };

vertex Out full(uint id [[vertex_id]]) {
    float2 p = float2((id << 1) & 2, id & 2);
    Out o;
    o.position = float4(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
    return o;
}

struct In { float4 position [[attribute(0)]]; };
vertex Out mesh(In in [[stage_in]]) {
    Out o;
    o.position = in.position;
    return o;
}

struct FillParams { float4 colour; float depth; };
fragment float4 fill(Out in [[stage_in]], constant FillParams& p [[buffer(0)]]) {
    return p.colour;
}

struct Block { float4 pad; float4 colour; };
fragment float4 gx(Out in [[stage_in]], constant Block& u [[buffer(0)]],
                   texture2d<float> map [[texture(0)]], sampler s [[sampler(0)]]) {
    return u.colour * map.sample(s, float2(0.25, 0.25));
}

struct CopyParams { uint x; uint y; uint pad0; uint pad1; };
fragment float4 copy(Out in [[stage_in]], texture2d<float> efb [[texture(16)]],
                     depth2d<float> depth [[texture(0)]], constant CopyParams& p [[buffer(2)]]) {
    uint2 at = min(uint2(in.position.xy) + uint2(p.x, p.y), uint2(7, 7));
    return efb.read(at).bgra;
}

fragment float4 show(Out in [[stage_in]], texture2d<float> t [[texture(16)]],
                     sampler s [[sampler(9)]]) {
    return t.sample(s, in.position.xy / float2(t.get_width(), t.get_height()));
}
"#;

fn texel(bytes: &[u8], x: usize, y: usize, pitch: usize) -> [u8; 4] {
    bytes[y * pitch + x * 4..][..4]
        .try_into()
        .expect("four bytes")
}

fn floats(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|f| f.to_le_bytes()).collect()
}

#[test]
fn executes_lists_and_presents() {
    let Some(device) = Device::new() else {
        eprintln!("no Metal device; skipped");
        return;
    };
    let gpu = Metal::new(device, Options::new(8, 8)).expect("executor");
    let pitch = (8 * 4u32).next_multiple_of(u32::from(gpu.caps().copy_row_alignment));
    let p = pitch as usize;

    // Objects, inside a validation scope that must stay clean.
    gpu.push_error_scope(ErrorFilter::Validation);
    let shader = gpu.create_shader(ShaderCode::Text(SHADERS));
    let keep = DepthState {
        compare: CompareFunction::Always,
        write: false,
    };
    let mut fill = PipelineDesc::new(PipelineKind::Fill, shader, "full", "fill", Binding::fill());
    fill.depth = Some(keep);
    let fill = gpu.create_pipeline(&fill);
    let copy = gpu.create_pipeline(&PipelineDesc::new(
        PipelineKind::Copy,
        shader,
        "full",
        "copy",
        Binding::copy(false),
    ));
    let mut gx = PipelineDesc::new(PipelineKind::Gx, shader, "mesh", "gx", Binding::gx(false));
    gx.depth = Some(DepthState {
        compare: CompareFunction::Always,
        write: true,
    });
    gx.vertex = Some(VertexLayout {
        stride: 16,
        attributes: vec![VertexAttribute {
            format: VertexFormat::Float32x4,
            offset: 0,
            location: 0,
        }],
    });
    let gx = gpu.create_pipeline(&gx);
    let mut show = PipelineDesc::new(PipelineKind::Blit, shader, "full", "show", Vec::new());
    show.format = Format::Bgra8;
    let made = Rc::new(Cell::new(None));
    let sink = made.clone();
    gpu.create_pipeline_async(
        &show,
        Box::new(move |s| sink.set(Some((s.status, s.value)))),
    );

    let target = Roles::TARGET | Roles::SAMPLED | Roles::COPY_SOURCE;
    let efb = gpu.create_texture(&TextureDesc::new(8, 8, target | Roles::ZEROED));
    let depth = gpu.create_texture(&TextureDesc {
        format: Format::Depth32f,
        ..TextureDesc::new(8, 8, target)
    });
    let image = gpu.create_texture(&TextureDesc::new(2, 2, Roles::SAMPLED | Roles::COPY_DEST));
    let copied = gpu.create_texture(&TextureDesc::new(8, 8, target));
    let moved = gpu.create_texture(&TextureDesc::new(8, 8, target | Roles::COPY_DEST));
    let sampler = gpu.create_sampler(&SamplerDesc::default());
    let slots = [0; 3].map(|_| gpu.create_read_slot(pitch * 8));

    let scope = Rc::new(Cell::new(None));
    let sink = scope.clone();
    gpu.pop_error_scope(Box::new(move |s| sink.set(Some(s.status))));
    gpu.poll(true);
    assert_eq!(scope.get(), Some(Status::Ok), "validation scope");
    let (status, word) = made.get().expect("async pipeline settled");
    assert_eq!(status, Status::Ok);
    let show = Pipeline(word);
    for id in [fill, copy, gx, show] {
        assert_ne!(id, Pipeline::NONE);
    }

    // The EFB list.
    let mut list = List::new();
    let upload = gpu.reserve(&mut list, Ring::Upload, 16, 4);
    gpu.span_mut(&mut list, upload)
        .copy_from_slice(&[128u8; 16]);
    list.upload(image, 0, Rect::sized(2, 2), upload, 8);
    list.pass(PassDesc {
        colour_start: Start::Clear,
        clear_colour: [0.0, 0.0, 0.0, 1.0],
        depth_start: Start::Clear,
        clear_depth: 1.0,
        ..PassDesc::load(efb, depth)
    });
    let mut params = [0u32; 8];
    params[2] = 1f32.to_bits();
    params[3] = 1f32.to_bits();
    list.fill(Fill {
        rect: Rect::sized(8, 8),
        pipeline: fill,
        depth: keep,
        params,
    });
    let uniforms = gpu.reserve(&mut list, Ring::Uniform, 32, 16);
    let block = floats(&[0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0]);
    gpu.span_mut(&mut list, uniforms).copy_from_slice(&block);
    let vertices = gpu.reserve(&mut list, Ring::Vertex, 48, 16);
    let corners = floats(&[
        -1.0, 3.0, 0.5, 1.0, -1.0, -1.0, 0.5, 1.0, 3.0, -1.0, 0.5, 1.0,
    ]);
    gpu.span_mut(&mut list, vertices).copy_from_slice(&corners);
    let indices = gpu.reserve(&mut list, Ring::Index, 12, 4);
    let index_bytes: Vec<u8> = [0u32, 1, 2].iter().flat_map(|i| i.to_le_bytes()).collect();
    gpu.span_mut(&mut list, indices)
        .copy_from_slice(&index_bytes);
    list.pipeline(gx, DepthState::default());
    list.bind(&[
        Entry::uniform(0, uniforms.chunk, 32),
        Entry::texture(1, image, 0, 0),
        Entry::sampler(9, sampler),
    ]);
    list.uniforms(uniforms.offset);
    list.geometry(vertices, 48, Some(indices), 12);
    list.scissor(Rect::sized(4, 4));
    list.draw(0, 3, true);
    list.end_pass();
    let mut copy_params = [0u32; 16];
    copy_params[0] = 1;
    list.copy(&Copy {
        dest: copied,
        colour: efb,
        depth,
        pipeline: copy,
        params: copy_params,
    });
    list.copy_texture(efb, 0, moved, 0, 8, 8);
    let read = |texture, slot| Read {
        texture,
        mip: 0,
        aspect: Aspect::All,
        rect: Rect::sized(8, 8),
        slot,
        offset: 0,
        bytes_per_row: pitch,
    };
    list.read(read(efb, slots[0]));
    list.read(read(copied, slots[1]));
    list.read(Read {
        aspect: Aspect::Depth,
        ..read(depth, slots[2])
    });
    let serial = gpu.submit(&list);
    gpu.wait(serial);
    assert_eq!(gpu.read_state(slots[0]), ReadState::Ready);

    // GX draw: uniform (1, 0, 1, 1) times the 128 image, inside the 4x4 scissor; blue fill
    // elsewhere.
    let gx_texel = [128, 0, 128, 128];
    let efb_bytes = gpu.read_with(slots[0], <[u8]>::to_vec);
    assert_eq!(texel(&efb_bytes, 0, 0, p), gx_texel);
    assert_eq!(texel(&efb_bytes, 3, 3, p), gx_texel);
    assert_eq!(
        texel(&efb_bytes, 4, 0, p),
        [0, 0, 255, 255],
        "fill outside the scissor"
    );
    assert_eq!(texel(&efb_bytes, 7, 7, p), [0, 0, 255, 255]);
    // EFB copy: shifted one texel right, swizzled to BGRA.
    let copied_bytes = gpu.read_with(slots[1], <[u8]>::to_vec);
    assert_eq!(texel(&copied_bytes, 0, 0, p), gx_texel);
    assert_eq!(texel(&copied_bytes, 3, 0, p), [255, 0, 0, 255]);
    // Depth: the GX draw wrote 0.5, the fill kept the cleared 1.0.
    let depth_bytes = gpu.take_read(slots[2]);
    assert_eq!(texel(&depth_bytes, 0, 0, p), 0.5f32.to_le_bytes());
    assert_eq!(texel(&depth_bytes, 5, 5, p), 1f32.to_le_bytes());
    assert_eq!(gpu.read_state(slots[2]), ReadState::Idle);

    // Presentation of the moved EFB to the offscreen surface (BGRA).
    let surface = gpu.acquire_surface();
    let mut list = List::new();
    list.present(&Present {
        target: surface,
        pipeline: show,
        sampler,
        viewport: [0.0, 0.0, 8.0, 8.0],
        top: moved,
        bottom: alchemii_gfx::Texture::NONE,
        params: None,
    });
    let serial = gpu.submit(&list);
    gpu.wait(serial);
    let (pixels, stride) = gpu.surface_pixels(surface).expect("presented pixels");
    let stride = stride as usize;
    assert_eq!(texel(&pixels, 1, 1, stride), gx_texel, "GX texel in BGRA");
    assert_eq!(
        texel(&pixels, 6, 6, stride),
        [255, 0, 0, 255],
        "blue fill in BGRA"
    );
    gpu.release_surface(surface);

    for t in [efb, depth, image, copied, moved] {
        gpu.release_texture(t, true);
    }
    for id in [fill, copy, gx, show] {
        gpu.release_pipeline(id);
    }
    gpu.release_sampler(sampler);
    for slot in slots {
        gpu.destroy_read_slot(slot);
    }
    gpu.release_deferred();
    gpu.poll(true);
}

/// A texture nothing wrote reads as zero, also where a reused one held something else, and
/// where only a part of it was written.
#[test]
fn unwritten_texels_read_as_zero() {
    let Some(device) = Device::new() else {
        eprintln!("no Metal device; skipped");
        return;
    };
    let gpu = Metal::new(device, Options::new(8, 8)).expect("executor");
    let pitch = (8 * 4u32).next_multiple_of(u32::from(gpu.caps().copy_row_alignment));
    let desc = TextureDesc {
        levels: 2,
        ..TextureDesc::new(
            8,
            8,
            Roles::TARGET | Roles::SAMPLED | Roles::COPY_SOURCE | Roles::COPY_DEST,
        )
    };
    let whole = Rect::sized(8, 8);
    let upload = |list: &mut List, texture, level, rect: Rect| {
        let bytes = rect.width * 4 * rect.height;
        let span = gpu.reserve(list, Ring::Upload, bytes, 4);
        gpu.span_mut(list, span).fill(255);
        list.upload(texture, level, rect, span, rect.width * 4);
    };
    let slot = gpu.create_read_slot(pitch * 8);
    let read = |texture, mip, rect| Read {
        texture,
        mip,
        aspect: Aspect::All,
        rect,
        slot,
        offset: 0,
        bytes_per_row: pitch,
    };
    // Which texels of the read are set; every texel is all zeros or all ones.
    let run = |list: &List, size: usize| -> Vec<bool> {
        let serial = gpu.submit(list);
        gpu.wait(serial);
        gpu.poll(true);
        let mut set = Vec::new();
        let bytes = gpu.take_read(slot);
        for y in 0..size {
            for x in 0..size {
                let t = texel(&bytes, x, y, pitch as usize);
                assert!(t == [0; 4] || t == [255; 4], "{t:?} at {x},{y}");
                set.push(t == [255; 4]);
            }
        }
        set
    };
    // Each case gets the texture the case before filled.
    let fill_and_release = |texture| {
        let mut list = List::new();
        upload(&mut list, texture, 0, whole);
        upload(&mut list, texture, 1, Rect::sized(4, 4));
        let serial = gpu.submit(&list);
        gpu.wait(serial);
        gpu.release_texture(texture, false);
        gpu.release_deferred();
    };
    fill_and_release(gpu.create_texture(&desc));

    // Nothing written.
    let texture = gpu.create_texture(&desc);
    let mut list = List::new();
    list.read(read(texture, 0, whole));
    assert_eq!(run(&list, 8), [false; 64]);
    fill_and_release(texture);

    // A part of a level uploaded, then another part in a later list.
    let texture = gpu.create_texture(&desc);
    let mut list = List::new();
    upload(&mut list, texture, 0, Rect::sized(4, 2));
    list.read(read(texture, 0, whole));
    let first: Vec<bool> = (0..64).map(|i| i % 8 < 4 && i / 8 < 2).collect();
    assert_eq!(run(&list, 8), first);
    let mut list = List::new();
    upload(
        &mut list,
        texture,
        0,
        Rect {
            x: 4,
            y: 4,
            width: 4,
            height: 4,
        },
    );
    list.read(read(texture, 0, whole));
    let both: Vec<bool> = (0..64)
        .map(|i| first[i] || (i % 8 >= 4 && i / 8 >= 4))
        .collect();
    assert_eq!(run(&list, 8), both);
    fill_and_release(texture);

    // One level uploaded as a whole: the other still reads as zero, and the first keeps its
    // contents when that is settled.
    let texture = gpu.create_texture(&desc);
    let mut list = List::new();
    upload(&mut list, texture, 0, whole);
    list.read(read(texture, 1, Rect::sized(4, 4)));
    assert_eq!(run(&list, 4), [false; 16]);
    let mut list = List::new();
    list.read(read(texture, 0, whole));
    assert_eq!(run(&list, 8), [true; 64]);
    fill_and_release(texture);

    // A part copied from another texture, and a pass that loads.
    let texture = gpu.create_texture(&desc);
    let source = gpu.create_texture(&TextureDesc { levels: 1, ..desc });
    let mut list = List::new();
    upload(&mut list, source, 0, whole);
    list.copy_texture(source, 0, texture, 0, 3, 8);
    list.read(read(texture, 0, whole));
    let part: Vec<bool> = (0..64).map(|i| i % 8 < 3).collect();
    assert_eq!(run(&list, 8), part);
    fill_and_release(texture);
    let texture = gpu.create_texture(&desc);
    let mut list = List::new();
    list.pass(PassDesc::load(texture, Texture::NONE));
    list.end_pass();
    list.read(read(texture, 0, whole));
    assert_eq!(run(&list, 8), [false; 64]);
}

/// A blocking poll waits for a read nobody registered a waiter for.
#[test]
fn blocking_poll_finishes_reads_without_waiters() {
    let Some(device) = Device::new() else {
        eprintln!("no Metal device; skipped");
        return;
    };
    let gpu = Metal::new(device, Options::new(8, 8)).expect("executor");
    let size = 2048u32;
    let texture = gpu.create_texture(&TextureDesc::new(
        size,
        size,
        Roles::TARGET | Roles::COPY_SOURCE,
    ));
    let slot = gpu.create_read_slot(size * 4 * size);
    for _ in 0..8 {
        let mut list = List::new();
        list.read(Read {
            texture,
            mip: 0,
            aspect: Aspect::All,
            rect: Rect::sized(size, size),
            slot,
            offset: 0,
            bytes_per_row: size * 4,
        });
        gpu.submit(&list);
        gpu.poll(true);
        assert_eq!(gpu.read_state(slot), ReadState::Ready);
        gpu.take_read(slot);
    }
}
