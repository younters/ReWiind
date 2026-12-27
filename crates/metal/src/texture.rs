//! Private textures, mip views, the spare pool and samplers (`zig/gfx/metal/objects.zig`
//! texture half, `zig/metal/resource.zig` `newPrivateTexture` and `newSampler`).

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSRange;
use objc2_metal::{
    MTLDevice as _, MTLSamplerAddressMode, MTLSamplerDescriptor, MTLSamplerMinMagFilter,
    MTLSamplerMipFilter, MTLSamplerState, MTLStorageMode, MTLTexture, MTLTextureDescriptor,
    MTLTextureType, MTLTextureUsage,
};

use crate::Serial;
use crate::device::{Device, Error, Format, MAX_TEXTURE_SIZE, fits};
use crate::queue::Queue;

pub type MtlTexture = ProtocolObject<dyn MTLTexture>;
pub type MtlSampler = ProtocolObject<dyn MTLSamplerState>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// What a texture is made from. `roles` is the renderer's role word, opaque here: the spare
/// pool only hands a texture back for an identical spec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureSpec {
    pub width: u32,
    pub height: u32,
    pub levels: u32,
    pub samples: u32,
    pub format: Format,
    pub sampled: bool,
    pub target: bool,
    pub roles: u32,
}

impl TextureSpec {
    fn valid(&self) -> bool {
        let max_levels = 32 - self.width.max(self.height).leading_zeros();
        self.width != 0
            && self.height != 0
            && self.width <= MAX_TEXTURE_SIZE
            && self.height <= MAX_TEXTURE_SIZE
            && self.levels != 0
            && self.levels <= max_levels
            && (self.samples == 1
                || (matches!(self.samples, 2 | 4 | 8) && self.levels == 1 && self.target))
    }

    /// Four bytes per sample, with a conservative bound for the mip chain.
    fn bytes(&self) -> u64 {
        u64::from(self.width)
            * u64::from(self.height)
            * u64::from(self.samples)
            * if self.levels > 1 { 8 } else { 4 }
    }
}

pub struct Texture {
    pub object: Retained<MtlTexture>,
    pub spec: TextureSpec,
    /// Mip levels nothing has written since the texture was handed out, a bit each. They must
    /// read as zero.
    pub unwritten: u32,
    views: Vec<(u32, u32, Retained<MtlTexture>)>,
}

impl Texture {
    /// A private texture. Every new texture can be a render target, so it can be cleared.
    pub fn new(device: &Device, spec: TextureSpec) -> Result<Texture, Error> {
        if !spec.valid() {
            return Err(Error::Validation("invalid Metal texture descriptor".into()));
        }
        let object = new_private(
            device,
            spec.format,
            spec.width,
            spec.height,
            spec.levels,
            spec.samples,
            spec.sampled,
        )
        .ok_or_else(|| Error::OutOfMemory("Metal texture allocation failed".into()))?;
        Ok(Texture {
            object,
            spec,
            unwritten: 0,
            views: Vec::new(),
        })
    }

    /// Wraps a texture made elsewhere (a drawable's).
    pub fn wrap(object: Retained<MtlTexture>, spec: TextureSpec) -> Texture {
        Texture {
            object,
            spec,
            unwritten: 0,
            views: Vec::new(),
        }
    }

    /// Marks mip `level` as written as a whole, or about to be, and tells whether it was unwritten.
    pub fn written(&mut self, level: u32) -> bool {
        let bit = 1 << level;
        let fresh = self.unwritten & bit != 0;
        self.unwritten &= !bit;
        fresh
    }

    pub fn extent(&self, level: u32) -> (u32, u32) {
        assert!(
            level < self.spec.levels && level < 32,
            "Metal texture mip out of bounds"
        );
        (
            (self.spec.width >> level).max(1),
            (self.spec.height >> level).max(1),
        )
    }

    /// Panics when `rect` is outside mip `level`.
    pub fn check(&self, level: u32, rect: Rect) {
        let (width, height) = self.extent(level);
        assert!(
            fits(u64::from(width), u64::from(rect.x), u64::from(rect.width))
                && fits(u64::from(height), u64::from(rect.y), u64::from(rect.height)),
            "Metal texture region out of bounds"
        );
    }

    /// The texture itself for its whole mip chain, else a cached view of `count` mips from
    /// `base` (0 for all the rest).
    pub fn view(&mut self, base: u32, count: u32) -> &MtlTexture {
        let levels = self.spec.levels;
        assert!(
            base < levels && count <= levels - base,
            "Metal texture view mip range is invalid"
        );
        let count = if count == 0 { levels - base } else { count };
        if base == 0 && count == levels {
            return &self.object;
        }
        if let Some(index) = self.views.iter().position(|v| v.0 == base && v.1 == count) {
            return &self.views[index].2;
        }
        let kind = if self.spec.samples == 1 {
            MTLTextureType::MTLTextureType2D
        } else {
            MTLTextureType::MTLTextureType2DMultisample
        };
        // SAFETY: a mip range inside the texture (checked above), one slice, the same format.
        let view = unsafe {
            self.object
                .newTextureViewWithPixelFormat_textureType_levels_slices(
                    self.spec.format.pixel_format(),
                    kind,
                    NSRange::new(base as usize, count as usize),
                    NSRange::new(0, 1),
                )
        }
        .expect("Metal could not create a sampled mip view");
        self.views.push((base, count, view));
        &self.views.last().expect("view just pushed").2
    }

    /// Keeps the texture and its views alive until `serial` completes.
    pub fn retire(self, queue: &mut Queue, serial: Serial) {
        for (_, _, view) in self.views {
            queue.retire(view, serial);
        }
        queue.retire(self.object, serial);
    }
}

fn new_private(
    device: &Device,
    format: Format,
    width: u32,
    height: u32,
    levels: u32,
    samples: u32,
    sampled: bool,
) -> Option<Retained<MtlTexture>> {
    // SAFETY: a plain allocation.
    let desc = unsafe { MTLTextureDescriptor::new() };
    desc.setTextureType(if samples > 1 {
        MTLTextureType::MTLTextureType2DMultisample
    } else {
        MTLTextureType::MTLTextureType2D
    });
    desc.setPixelFormat(format.pixel_format());
    // SAFETY: sizes and counts were validated by the caller (`TextureSpec::valid`, or the
    // presenter's surface size against the device limit).
    unsafe {
        desc.setWidth(width as usize);
        desc.setHeight(height as usize);
        desc.setMipmapLevelCount(levels as usize);
        desc.setSampleCount(samples as usize);
    }
    desc.setStorageMode(MTLStorageMode::Private);
    let mut usage = MTLTextureUsage::RenderTarget;
    if sampled {
        usage |= MTLTextureUsage::ShaderRead;
    }
    desc.setUsage(usage);
    device.device.newTextureWithDescriptor(&desc)
}

/// A private BGRA8 render target (the presenter's offscreen surface).
pub fn new_target(device: &Device, width: u32, height: u32) -> Option<Retained<MtlTexture>> {
    new_private(device, Format::Bgra8, width, height, 1, 1, false)
}

/// Destroyed textures kept for reuse by an identical spec once their last use completed.
#[derive(Default)]
pub struct Spares {
    spares: Vec<(Texture, Serial, u64)>,
    bytes: u64,
}

const SPARE_BUDGET: u64 = 64 << 20;

impl Spares {
    /// A spare with exactly `spec` whose last use has completed.
    pub fn take(&mut self, spec: &TextureSpec, done: Serial) -> Option<Texture> {
        let index = self
            .spares
            .iter()
            .position(|(t, last, _)| *last <= done && t.spec == *spec)?;
        let (texture, _, bytes) = self.spares.swap_remove(index);
        self.bytes -= bytes;
        Some(texture)
    }

    /// Keeps `texture`, last used at `serial`, or retires it when the pool is full.
    pub fn put(&mut self, texture: Texture, serial: Serial, queue: &mut Queue) {
        let bytes = texture.spec.bytes();
        if bytes > SPARE_BUDGET - self.bytes {
            return texture.retire(queue, serial);
        }
        self.bytes += bytes;
        self.spares.push((texture, serial, bytes));
    }

    pub fn clear(&mut self, queue: &mut Queue, serial: Serial) {
        for (texture, _, _) in self.spares.drain(..) {
            texture.retire(queue, serial);
        }
        self.bytes = 0;
    }
}

/// A sampler: address modes for u and v, filters and the LOD clamp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplerSpec {
    pub address_u: MTLSamplerAddressMode,
    pub address_v: MTLSamplerAddressMode,
    pub mag: MTLSamplerMinMagFilter,
    pub min: MTLSamplerMinMagFilter,
    pub mip: MTLSamplerMipFilter,
    pub lod_min: f32,
    pub lod_max: f32,
}

/// Anisotropy is done in the shader on Metal, so samplers never carry it.
pub fn sampler(device: &Device, spec: &SamplerSpec) -> Result<Retained<MtlSampler>, Error> {
    if !(spec.lod_min >= 0.0 && spec.lod_max >= spec.lod_min) {
        return Err(Error::Validation(
            "unsupported Metal sampler descriptor".into(),
        ));
    }
    let desc = MTLSamplerDescriptor::new();
    desc.setSAddressMode(spec.address_u);
    desc.setTAddressMode(spec.address_v);
    desc.setRAddressMode(MTLSamplerAddressMode::ClampToEdge);
    desc.setMinFilter(spec.min);
    desc.setMagFilter(spec.mag);
    desc.setMipFilter(spec.mip);
    desc.setLodMinClamp(spec.lod_min);
    desc.setLodMaxClamp(spec.lod_max);
    device
        .device
        .newSamplerStateWithDescriptor(&desc)
        .ok_or_else(|| Error::OutOfMemory("Metal sampler allocation failed".into()))
}

/// WebGPU address mode order: clamp to edge, repeat, mirror repeat.
pub fn address_mode(index: u32) -> MTLSamplerAddressMode {
    match index {
        1 => MTLSamplerAddressMode::Repeat,
        2 => MTLSamplerAddressMode::MirrorRepeat,
        _ => MTLSamplerAddressMode::ClampToEdge,
    }
}

/// WebGPU filter order: nearest, linear.
pub fn filter(index: u32) -> MTLSamplerMinMagFilter {
    if index == 1 {
        MTLSamplerMinMagFilter::Linear
    } else {
        MTLSamplerMinMagFilter::Nearest
    }
}

/// WebGPU mipmap filter order: nearest, linear (Metal adds "not mipmapped" before them).
pub fn mip_filter(index: u32) -> MTLSamplerMipFilter {
    if index == 1 {
        MTLSamplerMipFilter::Linear
    } else {
        MTLSamplerMipFilter::Nearest
    }
}
