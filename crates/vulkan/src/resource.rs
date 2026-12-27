//! Buffers, images, views and samplers. Port of the kept half of `zig/vulkan/resource.zig`:
//! no handle tables, no zeroing of every new image (the executor clears a mip only when a
//! read or a partial write needs its initial contents), no queue-write staging.

use ash::vk;

use crate::barrier::{Tracker, Use};
use crate::device::Device;
use crate::memory::{Allocation, Class, Dedicated};
use crate::{Error, Result};

/// A persistently mapped buffer.
pub struct Buffer {
    pub handle: vk::Buffer,
    pub allocation: Allocation,
    /// Usable bytes (at least 4).
    pub size: u64,
}

impl Buffer {
    /// Creates a buffer in host-visible memory of `class` (`Write` or `Read`).
    pub fn new(
        device: &Device,
        size: u64,
        usage: vk::BufferUsageFlags,
        class: Class,
    ) -> Result<Self> {
        assert!(class != Class::Image, "buffers live in host-visible memory");
        let size = size.max(4);
        // Map-only buffers still need a nonzero usage.
        let usage = if usage.is_empty() {
            vk::BufferUsageFlags::TRANSFER_DST
        } else {
            usage
        };
        let info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: a plain buffer description.
        let handle = device.check(unsafe { device.raw().create_buffer(&info, None) })?;
        let mut dedicated = vk::MemoryDedicatedRequirements::default();
        let mut requirements = vk::MemoryRequirements2::default().push_next(&mut dedicated);
        // SAFETY: the buffer belongs to this device.
        unsafe {
            device.raw().get_buffer_memory_requirements2(
                &vk::BufferMemoryRequirementsInfo2::default().buffer(handle),
                &mut requirements,
            );
        }
        let requirements = requirements.memory_requirements;
        let which = if dedicated.requires_dedicated_allocation != 0 {
            Dedicated::Buffer(handle)
        } else {
            Dedicated::No
        };
        let allocation = device.allocate(requirements, class, which);
        let allocation = match allocation {
            Ok(allocation) => allocation,
            Err(error) => {
                // SAFETY: the buffer has no memory bound and is unused.
                unsafe { device.raw().destroy_buffer(handle, None) };
                return Err(error);
            }
        };
        // SAFETY: the allocation satisfies the buffer's requirements.
        if let Err(error) = device.check(unsafe {
            device
                .raw()
                .bind_buffer_memory(handle, allocation.memory, allocation.offset)
        }) {
            // SAFETY: as above.
            unsafe { device.raw().destroy_buffer(handle, None) };
            device
                .memory
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .release(device, allocation);
            return Err(error);
        }
        Ok(Self {
            handle,
            allocation,
            size,
        })
    }

    /// The mapped bytes. The caller must not write bytes the GPU may be reading, nor read bytes
    /// the GPU may be writing (wait for the serial first, then `invalidate`).
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: the allocation maps at least `size` bytes for the buffer's lifetime, and the
        // exclusive borrow keeps other host code from aliasing them.
        unsafe { std::slice::from_raw_parts_mut(self.allocation.mapped(), self.size as usize) }
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: as in `bytes_mut`, shared.
        unsafe { std::slice::from_raw_parts(self.allocation.mapped(), self.size as usize) }
    }

    pub fn flush(&self, device: &Device, offset: u64, size: u64) -> Result<()> {
        self.allocation.flush(device, offset, size)
    }

    pub fn invalidate(&self, device: &Device, offset: u64, size: u64) -> Result<()> {
        self.allocation.invalidate(device, offset, size)
    }

    /// Destroys the buffer. The GPU must have finished every use of it.
    pub fn destroy(self, device: &Device) {
        // SAFETY: the caller guarantees no pending use.
        unsafe { device.raw().destroy_buffer(self.handle, None) };
        device
            .memory
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .release(device, self.allocation);
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ImageUsage {
    pub target: bool,
    pub sampled: bool,
    pub copy_source: bool,
    pub copy_dest: bool,
}

#[derive(Clone, Copy)]
pub struct ImageDesc {
    pub width: u32,
    pub height: u32,
    pub levels: u32,
    pub samples: u32,
    /// `R8G8B8A8_UNORM`, `B8G8R8A8_UNORM` or `D32_SFLOAT`.
    pub format: vk::Format,
    pub usage: ImageUsage,
}

pub struct Image {
    pub handle: vk::Image,
    pub allocation: Allocation,
    pub width: u32,
    pub height: u32,
    pub levels: u32,
    pub samples: u32,
    pub format: vk::Format,
    pub usage: ImageUsage,
    pub tracker: Tracker,
    /// Views made so far, by base mip and mip count; they live as long as the image.
    views: Vec<(u32, u32, vk::ImageView)>,
}

impl Image {
    pub fn new(device: &Device, desc: &ImageDesc) -> Result<Self> {
        let depth = desc.format == vk::Format::D32_SFLOAT;
        if !matches!(
            desc.format,
            vk::Format::R8G8B8A8_UNORM
                | vk::Format::R8G8B8A8_SRGB
                | vk::Format::B8G8R8A8_UNORM
                | vk::Format::D32_SFLOAT
        ) {
            return Err(Error::Invalid("image format"));
        }
        let largest = desc.width.max(desc.height);
        if desc.width == 0
            || desc.height == 0
            || largest > device.limits().max_image_dimension2_d
            || desc.levels == 0
            || desc.levels > largest.ilog2() + 1
            || !matches!(desc.samples, 1 | 2 | 4 | 8)
            || (desc.samples > 1 && (desc.levels != 1 || !desc.usage.target))
        {
            return Err(Error::Invalid("image description"));
        }
        // Transfer destination always: a mip may be cleared before its first read.
        let mut usage = vk::ImageUsageFlags::TRANSFER_DST;
        if desc.usage.copy_source {
            usage |= vk::ImageUsageFlags::TRANSFER_SRC;
        }
        if desc.usage.sampled {
            usage |= vk::ImageUsageFlags::SAMPLED;
        }
        if desc.usage.target {
            usage |= if depth {
                vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
            } else {
                vk::ImageUsageFlags::COLOR_ATTACHMENT
            };
        }
        // SAFETY: plain format query.
        let properties = unsafe {
            device
                .instance()
                .get_physical_device_image_format_properties(
                    device.physical(),
                    desc.format,
                    vk::ImageType::TYPE_2D,
                    vk::ImageTiling::OPTIMAL,
                    usage,
                    vk::ImageCreateFlags::empty(),
                )
        };
        let properties = match properties {
            Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED) => {
                return Err(Error::Unsupported("image format"));
            }
            other => device.check(other)?,
        };
        let samples = vk::SampleCountFlags::from_raw(desc.samples);
        if !properties.sample_counts.contains(samples)
            || desc.levels > properties.max_mip_levels
            || desc.width > properties.max_extent.width
            || desc.height > properties.max_extent.height
        {
            return Err(Error::Unsupported("image size, levels or samples"));
        }
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(desc.format)
            .extent(vk::Extent3D {
                width: desc.width,
                height: desc.height,
                depth: 1,
            })
            .mip_levels(desc.levels)
            .array_layers(1)
            .samples(samples)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: the description was checked against the device's format properties.
        let handle = device.check(unsafe { device.raw().create_image(&info, None) })?;
        let mut dedicated = vk::MemoryDedicatedRequirements::default();
        let mut requirements = vk::MemoryRequirements2::default().push_next(&mut dedicated);
        // SAFETY: the image belongs to this device.
        unsafe {
            device.raw().get_image_memory_requirements2(
                &vk::ImageMemoryRequirementsInfo2::default().image(handle),
                &mut requirements,
            );
        }
        let requirements = requirements.memory_requirements;
        let which = if dedicated.requires_dedicated_allocation != 0 {
            Dedicated::Image(handle)
        } else {
            Dedicated::No
        };
        let allocation = device.allocate(requirements, Class::Image, which);
        let allocation = match allocation {
            Ok(allocation) => allocation,
            Err(error) => {
                // SAFETY: the image has no memory bound and is unused.
                unsafe { device.raw().destroy_image(handle, None) };
                return Err(error);
            }
        };
        // SAFETY: the allocation satisfies the image's requirements.
        if let Err(error) = device.check(unsafe {
            device
                .raw()
                .bind_image_memory(handle, allocation.memory, allocation.offset)
        }) {
            // SAFETY: as above.
            unsafe { device.raw().destroy_image(handle, None) };
            device
                .memory
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .release(device, allocation);
            return Err(error);
        }
        Ok(Self {
            handle,
            allocation,
            width: desc.width,
            height: desc.height,
            levels: desc.levels,
            samples: desc.samples,
            format: desc.format,
            usage: desc.usage,
            tracker: Tracker::default(),
            views: Vec::new(),
        })
    }

    pub fn aspect(&self) -> vk::ImageAspectFlags {
        if self.format == vk::Format::D32_SFLOAT {
            vk::ImageAspectFlags::DEPTH
        } else {
            vk::ImageAspectFlags::COLOR
        }
    }

    pub fn mip_size(&self, mip: u32) -> vk::Extent3D {
        vk::Extent3D {
            width: (self.width >> mip).max(1),
            height: (self.height >> mip).max(1),
            depth: 1,
        }
    }

    pub fn layers_at(&self, mip: u32) -> vk::ImageSubresourceLayers {
        vk::ImageSubresourceLayers {
            aspect_mask: self.aspect(),
            mip_level: mip,
            base_array_layer: 0,
            layer_count: 1,
        }
    }

    /// Whether the rectangle lies inside `mip`.
    pub fn contains(&self, mip: u32, x: u32, y: u32, width: u32, height: u32) -> bool {
        if mip >= self.levels || width == 0 || height == 0 {
            return false;
        }
        let extent = self.mip_size(mip);
        u64::from(x) + u64::from(width) <= u64::from(extent.width)
            && u64::from(y) + u64::from(height) <= u64::from(extent.height)
    }

    /// Moves mips to `next` with the barriers the tracker needs.
    pub fn use_mips(
        &mut self,
        device: &Device,
        cmd: vk::CommandBuffer,
        mip: u32,
        count: u32,
        next: Use,
    ) {
        let (handle, aspect) = (self.handle, self.aspect());
        self.tracker
            .use_mips(device, cmd, handle, aspect, mip, count, next);
    }

    /// A 2D view of `count` mips from `mip`.
    pub fn view(&self, device: &Device, mip: u32, count: u32) -> Result<vk::ImageView> {
        if mip >= self.levels || count == 0 || count > self.levels - mip {
            return Err(Error::Invalid("image view mip range"));
        }
        let info = vk::ImageViewCreateInfo::default()
            .image(self.handle)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(self.format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: self.aspect(),
                base_mip_level: mip,
                level_count: count,
                base_array_layer: 0,
                layer_count: 1,
            });
        // SAFETY: the range lies inside the image.
        device.check(unsafe { device.raw().create_image_view(&info, None) })
    }

    /// A view of `count` mips from `mip`, made on first use and kept with the image: making
    /// views per submission costs a driver call each (CPU work on V3DV).
    pub fn cached_view(&mut self, device: &Device, mip: u32, count: u32) -> Result<vk::ImageView> {
        if let Some(&(_, _, view)) = self.views.iter().find(|(m, c, _)| (*m, *c) == (mip, count)) {
            return Ok(view);
        }
        let view = self.view(device, mip, count)?;
        self.views.push((mip, count, view));
        Ok(view)
    }

    /// Destroys the image and its views. The GPU must have finished every use of them.
    pub fn destroy(self, device: &Device) {
        // SAFETY: the caller guarantees no pending use.
        unsafe {
            for &(_, _, view) in &self.views {
                device.raw().destroy_image_view(view, None);
            }
            device.raw().destroy_image(self.handle, None)
        };
        device
            .memory
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .release(device, self.allocation);
    }
}

#[derive(Clone, Copy)]
pub struct SamplerParams {
    pub address_u: vk::SamplerAddressMode,
    pub address_v: vk::SamplerAddressMode,
    pub mag: vk::Filter,
    pub min: vk::Filter,
    pub mipmap: vk::SamplerMipmapMode,
    pub lod_min: f32,
    pub lod_max: f32,
}

pub fn create_sampler(device: &Device, params: &SamplerParams) -> Result<vk::Sampler> {
    if !params.lod_min.is_finite()
        || !params.lod_max.is_finite()
        || params.lod_min < 0.0
        || params.lod_min > params.lod_max
    {
        return Err(Error::Invalid("sampler LOD range"));
    }
    let info = vk::SamplerCreateInfo::default()
        .mag_filter(params.mag)
        .min_filter(params.min)
        .mipmap_mode(params.mipmap)
        .address_mode_u(params.address_u)
        .address_mode_v(params.address_v)
        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .min_lod(params.lod_min.min(1000.0))
        .max_lod(params.lod_max.min(1000.0))
        .max_anisotropy(1.0);
    // SAFETY: a plain sampler description.
    device.check(unsafe { device.raw().create_sampler(&info, None) })
}

/// A viewport with WebGPU's top-left origin: negative height, so the emitter's clip space and
/// the other back ends agree (`zig/vulkan/command.zig`, `viewportAt`).
pub fn viewport_at(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    min_depth: f32,
    max_depth: f32,
) -> vk::Viewport {
    vk::Viewport {
        x,
        y: y + height,
        width,
        height: -height,
        min_depth,
        max_depth,
    }
}
