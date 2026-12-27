//! Runs the emitter's EFB copy utilities (single- and multisampled) through the executor and
//! checks every output byte. The copy is a 2×2 box average (`copy_step` 2), so both the nested
//! footprint loops and the multisample resolve loop run; a loop that never ends fails on a fence
//! deadline instead of freezing the test. Skips without a Vulkan device with validation layers.

use std::sync::Arc;
use std::time::{Duration, Instant};

use alchemii_gfx::{
    Aspect, Backend, Binding, Copy, DepthState, Fill, Format, Id, List, MAX_PARAMS, PassDesc,
    PipelineDesc, PipelineKind, Read, Rect, Roles, Serial, ShaderCode, Start, Texture, TextureDesc,
};
use alchemii_shader::{Utility, utility_spirv};
use alchemii_vulkan::device::Validation;
use alchemii_vulkan::{Device, Error, Options, Vulkan};

const W: u32 = 16;
const H: u32 = 8;
const BACKGROUND: [u32; 3] = [51, 102, 153];
const RED: Rect = Rect {
    x: 3,
    y: 1,
    width: 6,
    height: 4,
};
const DEADLINE: Duration = Duration::from_secs(10);

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect()
}

/// Waits for `serial` against a deadline. A hung GPU fails the test; the handles are leaked so
/// unwinding does not wait for the device forever.
fn wait_or_fail(gpu: Vulkan, device: Arc<Device>, serial: Serial) -> (Vulkan, Arc<Device>) {
    let start = Instant::now();
    while gpu.completed() < serial {
        if start.elapsed() > DEADLINE {
            std::mem::forget(gpu);
            std::mem::forget(device);
            panic!("copy did not finish within {DEADLINE:?}: the shader does not terminate");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    gpu.poll(false);
    (gpu, device)
}

/// The expected copy texel: the integer average of the source's 2×2 block, opaque.
fn expected(x: u32, y: u32) -> [u8; 4] {
    let mut sum = [0; 3];
    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let (sx, sy) = (2 * x + dx, 2 * y + dy);
        let red =
            (RED.x..RED.x + RED.width).contains(&sx) && (RED.y..RED.y + RED.height).contains(&sy);
        let texel = if red { [255, 0, 0] } else { BACKGROUND };
        for (total, value) in sum.iter_mut().zip(texel) {
            *total += value;
        }
    }
    [
        (sum[0] / 4) as u8,
        (sum[1] / 4) as u8,
        (sum[2] / 4) as u8,
        255,
    ]
}

#[test]
fn efb_copies_average_and_finish() {
    let options = Options {
        validation: Validation::Required,
        synchronization_validation: true,
        ..Options::default()
    };
    let mut device = match Device::new(&options) {
        Ok(device) => Arc::new(device),
        Err(Error::LoaderNotFound | Error::NoDevice | Error::ValidationUnavailable) => {
            eprintln!("skipped: no Vulkan device with validation layers");
            return;
        }
        Err(error) => panic!("device: {error}"),
    };
    let mut gpu = Vulkan::new(Arc::clone(&device));
    let fill_shader = gpu.create_shader(ShaderCode::SpirV(&words(include_bytes!("data/fill.spv"))));

    for (kind, samples) in [(Utility::Copy, 1), (Utility::CopyMs, 4)] {
        let multisampled = samples > 1;
        let mut desc = PipelineDesc::new(
            PipelineKind::Fill,
            fill_shader,
            "vs_main",
            "fs_main",
            Binding::fill(),
        );
        desc.samples = samples;
        let fill = gpu.create_pipeline(&desc);
        let copy_words = utility_spirv(kind);
        let copy_shader = gpu.create_shader(ShaderCode::SpirV(&copy_words));
        let mut desc = PipelineDesc::new(
            PipelineKind::Copy,
            copy_shader,
            "vs_main",
            "fs_main",
            Binding::copy(multisampled),
        );
        desc.constants = [
            ("dynamic_copy", 0.0),
            ("wide_copy", 0.0),
            ("efb_scale", 1.0),
            ("copy_step", 2.0),
            ("frame_scale", 256.0),
            ("source_format", 0.0),
            ("copy_format", 16.0),
            ("copy_control", 0.0),
            ("copy_filter", 0.0),
        ]
        .map(|(name, value)| (name.to_owned(), value))
        .into();
        let copy = gpu.create_pipeline(&desc);
        gpu.destroy_shader(copy_shader);
        assert!(!fill.is_none() && !copy.is_none(), "{kind:?} pipelines");

        let mut colour_desc = TextureDesc::new(W, H, Roles::TARGET | Roles::SAMPLED);
        colour_desc.samples = samples;
        let colour = gpu.create_texture(&colour_desc);
        let mut depth_desc = TextureDesc::new(W, H, Roles::TARGET | Roles::SAMPLED);
        depth_desc.format = Format::Depth32f;
        let depth = gpu.create_texture(&depth_desc);
        let dest = gpu.create_texture(&TextureDesc::new(
            W / 2,
            H / 2,
            Roles::TARGET | Roles::COPY_SOURCE,
        ));
        let slot = gpu.create_read_slot(256 * H / 2);

        let mut list = List::new();
        let mut pass = PassDesc::load(colour, Texture::NONE);
        pass.colour_start = Start::Clear;
        pass.clear_colour = [0.2, 0.4, 0.6, 1.0];
        list.pass(pass);
        let mut red = [0; 8];
        red[0] = 1.0f32.to_bits();
        red[3] = 1.0f32.to_bits();
        list.fill(Fill {
            rect: RED,
            pipeline: fill,
            depth: DepthState::default(),
            params: red,
        });
        list.end_pass();
        let mut params = [0; MAX_PARAMS];
        params[..4].copy_from_slice(&[0, 0, W, H]);
        params[9] = 64; // The centre filter weight: 64/64.
        list.copy(&Copy {
            dest,
            colour,
            depth,
            pipeline: copy,
            params,
        });
        list.read(Read {
            texture: dest,
            mip: 0,
            aspect: Aspect::All,
            rect: Rect::sized(W / 2, H / 2),
            slot,
            offset: 0,
            bytes_per_row: 256,
        });
        let serial = gpu.submit(&list);
        (gpu, device) = wait_or_fail(gpu, device, serial);

        let bytes = gpu.take_read(slot);
        for y in 0..H / 2 {
            for x in 0..W / 2 {
                let at = (y * 256 + x * 4) as usize;
                assert_eq!(
                    bytes[at..at + 4],
                    expected(x, y),
                    "{kind:?} texel ({x}, {y})"
                );
            }
        }
        gpu.destroy_read_slot(slot);
        for texture in [colour, depth, dest] {
            gpu.release_texture(texture, true);
        }
        gpu.release_pipeline(fill);
        gpu.release_pipeline(copy);
        gpu.release_deferred();
    }
    gpu.destroy_shader(fill_shader);
    gpu.poll(true);
    drop(gpu);
    assert_eq!(
        device.validation_messages(),
        0,
        "validation reported problems"
    );
}
