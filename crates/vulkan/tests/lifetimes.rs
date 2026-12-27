//! Objects dropped while the GPU still uses them: frame after frame, textures, targets and
//! surfaces of changing sizes are replaced without waiting. The Vulkan validation layer reports
//! one that is freed too early.
//!
//! Metal's own checks (`MTL_DEBUG_LAYER=1`) are no judge of that through MoltenVK: it moves the
//! timeline semaphore on when the GPU signals it, a moment before Metal calls the command buffer
//! completed, and Metal then complains now and then about objects Vulkan allows to destroy. Use
//! `MTL_DEBUG_LAYER_ERROR_MODE=nslog` with them, or those complaints end the process.
//! Skips without a Vulkan device.

use std::sync::Arc;

use alchemii_gfx::{
    Aspect, Backend, Binding, BindingType, Blit, Entry, Format, Id, List, PassDesc, Pipeline,
    PipelineDesc, PipelineKind, Read, ReadState, Rect, Ring, Roles, Sampler, SamplerDesc,
    ShaderCode, Start, Texture, TextureDesc,
};
use alchemii_shader::Utility;
use alchemii_vulkan::device::Validation;
use alchemii_vulkan::{Device, Error, Options, Vulkan};

const FRAMES: u32 = 300;
const ALL: Roles =
    Roles(Roles::TARGET.0 | Roles::SAMPLED.0 | Roles::COPY_SOURCE.0 | Roles::COPY_DEST.0);

fn device(validation: Validation) -> Option<Arc<Device>> {
    match Device::new(&Options {
        validation,
        synchronization_validation: validation == Validation::Required,
        ..Options::default()
    }) {
        Ok(device) => Some(Arc::new(device)),
        Err(Error::LoaderNotFound | Error::NoDevice | Error::ValidationUnavailable) => {
            eprintln!("skipped: no such Vulkan device");
            None
        }
        Err(error) => panic!("device: {error}"),
    }
}

/// A pipeline that shows one texture in another.
fn show(gpu: &Vulkan, format: Format) -> Pipeline {
    let words = alchemii_shader::utility_spirv(Utility::Present);
    let shader = gpu.create_shader(ShaderCode::SpirV(&words));
    let bindings = vec![Binding::image(0), Binding::new(1, BindingType::Sampler)];
    let mut desc = PipelineDesc::new(PipelineKind::Blit, shader, "vs_main", "fs_main", bindings);
    desc.format = format;
    let pipeline = gpu.create_pipeline(&desc);
    assert!(!pipeline.is_none());
    gpu.destroy_shader(shader);
    pipeline
}

fn blit(list: &mut List, from: Texture, to: Texture, pipeline: Pipeline, sampler: Sampler) {
    let entries = [Entry::texture(0, from, 0, 1), Entry::sampler(1, sampler)];
    list.blit(&Blit::new(to, pipeline, &entries, &[]));
}

/// Each frame fills a new texture, takes it through a new target into a new surface and drops
/// all of them, with what else it can replace, right after the submission.
fn replace_everything(device: &Arc<Device>) {
    let gpu = Vulkan::new(Arc::clone(device));
    let slot = gpu.create_read_slot(256);
    let changing = gpu.create_texture(&TextureDesc::new(64, 64, ALL));
    for frame in 0..FRAMES {
        let (width, height) = (64 + frame % 7 * 90, 48 + frame % 5 * 70);
        gpu.configure_surface(width, height);
        let plain = show(&gpu, Format::Rgba8);
        let last = show(&gpu, gpu.surface_format().expect("a surface"));
        let sampler = gpu.create_sampler(&SamplerDesc::default());
        let picture = gpu.create_texture(&TextureDesc::new(64, 64, ALL));
        let target = gpu.create_texture(&TextureDesc::new(width, height, ALL));
        let surface = gpu.acquire_surface();
        let colour = frame.wrapping_mul(0x0113_1d35) | 0xff00_0000;

        let mut list = List::new();
        let span = gpu.reserve(&mut list, Ring::Upload, 64 * 64 * 4, 4);
        for texel in gpu.span_mut(&mut list, span).as_chunks_mut::<4>().0 {
            *texel = colour.to_le_bytes();
        }
        list.upload(picture, 0, Rect::sized(64, 64), span, 256);
        // The list itself replaces the image behind an id it has just used.
        list.copy_texture(picture, 0, changing, 0, 64, 64);
        list.texture(changing, TextureDesc::new(64, 64, ALL));
        list.copy_texture(picture, 0, changing, 0, 64, 64);
        list.pass(PassDesc {
            colour_start: Start::Clear,
            ..PassDesc::load(target, Texture::NONE)
        });
        list.end_pass();
        for _ in 0..8 {
            blit(&mut list, changing, target, plain, sampler);
        }
        blit(&mut list, target, surface, last, sampler);
        let checked = frame % 16 == 15;
        if checked {
            list.read(Read {
                texture: surface,
                mip: 0,
                aspect: Aspect::All,
                rect: Rect::sized(1, 1),
                slot,
                offset: 0,
                bytes_per_row: 256,
            });
        }
        list.destroy(target);
        let serial = gpu.submit(&list);
        gpu.release_surface(surface);
        gpu.release_texture(picture, true);
        gpu.release_pipeline(plain);
        gpu.release_pipeline(last);
        gpu.release_sampler(sampler);
        gpu.release_deferred();
        // Waiting frees what was dropped the moment the submission ends.
        if frame % 2 == 1 {
            gpu.wait(serial);
        }
        if checked {
            assert_eq!(gpu.read_state(slot), ReadState::Ready);
            let [r, g, b, a] = colour.to_le_bytes();
            assert_eq!(gpu.take_read(slot)[..4], [b, g, r, a], "frame {frame}");
        }
    }
    gpu.release_texture(changing, true);
    gpu.release_deferred();
    gpu.destroy_read_slot(slot);
}

#[test]
fn replaced_objects_outlive_their_last_use() {
    if let Some(device) = device(Validation::Off) {
        replace_everything(&device);
    }
}

#[test]
fn replaced_objects_pass_validation() {
    if let Some(device) = device(Validation::Required) {
        replace_everything(&device);
        assert_eq!(device.validation_messages(), 0);
    }
}
