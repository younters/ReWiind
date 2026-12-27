//! Device-level smoke test: clear, a constant-tinted fill under a scissor, an upload from a
//! ring and a read into a read slot, then the presenter's offscreen blit. Every expected
//! byte is exact (whole unorm values, nearest sampling at texel centres).
#![cfg(target_os = "macos")]

use objc2_metal::{
    MTLCompareFunction, MTLSamplerAddressMode, MTLSamplerMinMagFilter, MTLSamplerMipFilter,
};
use alchemii_metal::device::{Device, Format, READ_ROW_ALIGNMENT};
use alchemii_metal::encoder::{self, ColourAttachment, Encoder, Start};
use alchemii_metal::pipeline::{self, Compilation, DepthStates, PipelineSpec};
use alchemii_metal::presenter::{Presentation, Presenter};
use alchemii_metal::queue::Queue;
use alchemii_metal::read::{ReadSlot, ReadState};
use alchemii_metal::rings::Rings;
use alchemii_metal::texture::{self, Rect, SamplerSpec, Texture, TextureSpec};
use alchemii_metal::{library, pipeline::DepthState};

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

constant float tint [[function_constant(0)]];
struct Params { float4 colour; };

fragment float4 fill(Out in [[stage_in]], constant Params& p [[buffer(0)]]) {
    return p.colour * tint;
}

fragment float4 show(Out in [[stage_in]], texture2d<float> t [[texture(16)]], sampler s [[sampler(9)]]) {
    return t.sample(s, in.position.xy / float2(t.get_width(), t.get_height()));
}
"#;

#[test]
fn draws_uploads_reads_and_presents() {
    let Some(device) = Device::new() else {
        eprintln!("no Metal device; skipped");
        return;
    };
    eprintln!(
        "Metal device {}, validation requested: {}",
        device.name(),
        alchemii_metal::device::validation_requested()
    );
    let mut queue = Queue::new(&device).expect("queue");
    let mut rings = Rings::default();
    let library = library::compile(&device, SHADERS).expect("MSL compiles");
    assert!(library::compile(&device, "this is not MSL").is_err());

    let fill = PipelineSpec {
        library: &library,
        vertex_entry: "full",
        fragment_entry: "fill",
        constants: &[("tint", 1.0)],
        format: Format::Rgba8,
        write_mask: pipeline::webgpu_write_mask(0xf),
        samples: 1,
        depth: None,
        blend: None,
        vertex: None,
    };
    let fill = pipeline::compile(
        &device,
        pipeline::prepare(&device, &fill, None).expect("prepare"),
        None,
    )
    .expect("fill");
    let show = PipelineSpec {
        fragment_entry: "show",
        constants: &[],
        format: Format::Bgra8,
        ..fill_spec(&library)
    };
    let show = Compilation::start(
        &device,
        pipeline::prepare(&device, &show, None).expect("prepare"),
    );
    let mut depth_states = DepthStates::default();
    let _ = depth_states.get(
        &device,
        DepthState {
            compare: MTLCompareFunction::LessEqual,
            write: true,
        },
    );

    let spec = TextureSpec {
        width: 8,
        height: 8,
        levels: 1,
        samples: 1,
        format: Format::Rgba8,
        sampled: true,
        target: true,
        roles: 0,
    };
    let picture = Texture::new(&device, spec).expect("texture");
    let pitch = (8 * 4u32).next_multiple_of(READ_ROW_ALIGNMENT);
    let (mut slot, error) = ReadSlot::new(&device, pitch * 8);
    assert!(error.is_none());
    assert_eq!(slot.state(&mut queue), ReadState::Idle);

    let mut reservation = rings.open();
    let span = rings.reserve(&device, &mut queue, &mut reservation, 3, 16, 4);
    // SAFETY: the span is 16 writable bytes until submission.
    unsafe {
        std::ptr::copy_nonoverlapping([10u8, 20, 30, 40].repeat(4).as_ptr(), span.ptr.as_ptr(), 16)
    };

    let command = queue.command_buffer();
    let mut e = Encoder::new(command.clone());
    encoder::clear(&mut e, &picture.object, 1, false, |level| {
        picture.extent(level)
    });
    let colour = ColourAttachment {
        texture: &picture.object,
        level: 0,
        start: Start::Load,
        clear: [0.0; 4],
    };
    assert!(e.begin(Some(colour), None, (8, 8)));
    e.scissor(Rect {
        x: 0,
        y: 0,
        width: 4,
        height: 4,
    });
    e.set_pipeline(&fill.state, None);
    e.params(0, &[1.0f32, 0.2, 0.0, 1.0].map(f32::to_bits));
    e.draw(0, 3, false);
    e.end();
    let upload = rings.get(&reservation, 3, span.chunk, span.offset, 16);
    let rect = Rect {
        x: 6,
        y: 6,
        width: 2,
        height: 2,
    };
    picture.check(0, rect);
    encoder::upload(
        &mut e,
        &upload.object,
        span.offset,
        8,
        &picture.object,
        0,
        rect,
    );
    let serial = queue.next_serial();
    slot.begin(serial, queue.done);
    encoder::read(
        &mut e,
        &picture.object,
        0,
        Rect {
            x: 0,
            y: 0,
            width: 8,
            height: 8,
        },
        &slot.buffer().expect("slot").object,
        0,
        pitch,
    );
    e.finish_blit();
    rings.retire(&mut reservation, serial);
    queue.commit(command, serial);
    queue.wait(serial);
    rings.release(reservation);
    assert!(queue.take_errors().is_empty());
    assert_eq!(slot.state(&mut queue), ReadState::Ready);

    let texel = |bytes: &[u8], x: usize, y: usize, stride: usize| -> [u8; 4] {
        bytes[y * stride + x * 4..][..4]
            .try_into()
            .expect("four bytes")
    };
    let bytes = slot.bytes(&mut queue).to_vec();
    assert_eq!(texel(&bytes, 0, 0, pitch as usize), [255, 51, 0, 255]);
    assert_eq!(texel(&bytes, 3, 3, pitch as usize), [255, 51, 0, 255]);
    assert_eq!(texel(&bytes, 4, 0, pitch as usize), [0, 0, 0, 0]);
    assert_eq!(texel(&bytes, 7, 7, pitch as usize), [10, 20, 30, 40]);

    // The presenter's offscreen blit, through the background-compiled pipeline.
    let show = show.finish(&device, None).expect("show");
    let sampler = texture::sampler(
        &device,
        &SamplerSpec {
            address_u: MTLSamplerAddressMode::ClampToEdge,
            address_v: MTLSamplerAddressMode::ClampToEdge,
            mag: MTLSamplerMinMagFilter::Nearest,
            min: MTLSamplerMinMagFilter::Nearest,
            mip: MTLSamplerMipFilter::Nearest,
            lod_min: 0.0,
            lod_max: 32.0,
        },
    )
    .expect("sampler");
    let presenter = Presenter::new(&device, queue.event(), None, None, 3);
    let serial = queue.next_serial();
    let presentation = Presentation::new(
        serial,
        queue.command_buffer(),
        (8, 8),
        [0.0, 0.0, 8.0, 8.0],
        None,
        show.state.clone(),
        sampler,
        picture.object.clone(),
        None,
        None,
        false,
    );
    queue.track(
        presentation.command(),
        serial,
        Some(presentation.commit.clone()),
    );
    presenter.submit(presentation.clone()).send();
    queue.wait(serial);
    let (pixels, stride) = presentation
        .pixels(queue.failed(serial))
        .expect("presented pixels");
    assert_eq!(
        texel(&pixels, 1, 2, stride as usize),
        [0, 51, 255, 255],
        "BGRA"
    );
    assert_eq!(texel(&pixels, 6, 7, stride as usize), [30, 20, 10, 40]);
    assert_eq!(texel(&pixels, 5, 1, stride as usize), [0, 0, 0, 0]);
    queue.retire(presentation, serial);
    picture.retire(&mut queue, serial);
    slot.retire(&mut queue);
    drop(presenter);
    assert!(queue.take_errors().is_empty());
}

fn fill_spec(library: &library::Library) -> PipelineSpec<'_> {
    PipelineSpec {
        library,
        vertex_entry: "full",
        fragment_entry: "fill",
        constants: &[],
        format: Format::Rgba8,
        write_mask: pipeline::webgpu_write_mask(0xf),
        samples: 1,
        depth: None,
        blend: None,
        vertex: None,
    }
}
