//! The gfx executor: one command list encodes one primary command buffer. Port of
//! `zig/gfx/vulkan/executor.zig` and `pipelines.zig` (`docs/zig-vulkan.md`, "gfx executor").
//!
//! Two frames are in flight. Each owns a command pool, descriptor pools, its copies of the
//! list's rings in mapped buffers and a parameter buffer. A frame waits for its previous
//! serial before it resets. Objects released while frames may still use them go to a
//! graveyard tagged with the serial after which they are free.
//!
//! The barrier tracker keeps the last use of every image mip across submissions. A pass
//! moves its sampled textures to shader-read layout before dynamic rendering begins. A mip is
//! cleared on first use only when a read or a partial write needs its contents. Read slots
//! expose their mapped bytes after the serial completes, invalidated first.
//!
//! The reference profile stores every attachment even when the list permits discarding, and
//! bakes depth state into pipelines. The packed-logic path of the native profile is stage 8.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::ThreadId;

use ash::vk;
use alchemii_gfx::{
    self as gfx, Backend, Binding, BindingType, Caps, Entry, EntryKind, ErrorFilter, Format, Id,
    Ids, Kind, Language, Limit, List, PassDesc, Pipeline, PipelineDesc, ReadSlot, ReadState,
    Record, Rect, Ring, Sampler, SamplerDesc, Serial, Settled, Settlement, Shader, ShaderCode,
    Start, Status, Texture, TextureDesc, Waiter,
};

use crate::barrier::{self, Use};
use crate::device::Device;
use crate::memory::Class;
use crate::pipeline::{self, BindingKind, GraphicsDesc, Layout, LayoutBinding, ShaderModule};
use crate::resource::{self, Buffer, Image, ImageDesc, ImageUsage, SamplerParams};

/// Command frames in flight, shared by every thread that submits (the guest's renderer and
/// the window presenter). A submission waits for the one `FLIGHT` back on its frame. With
/// two, a field's submission waited for the previous field's GPU work, because the
/// presenter's blit took the other frame. That tied field handoff to GPU completion.
const FLIGHT: usize = 3;
const SETS_PER_POOL: u32 = 128;
/// The released surface textures kept for the next pictures.
const SPARE_SURFACES: usize = 2;

fn checked<T>(value: crate::Result<T>) -> T {
    value.unwrap_or_else(|error| {
        fatal(&error);
        panic!("Vulkan gfx: {error}")
    })
}

static ON_FATAL: std::sync::OnceLock<fn(&crate::Error)> = std::sync::OnceLock::new();

/// `tell` hears why this back end ends the process, just before it does. The first call counts.
pub fn on_fatal(tell: fn(&crate::Error)) {
    let _ = ON_FATAL.set(tell);
}

/// Running out of memory or losing the device ends the run with one message rather than a
/// panic on this thread and poisoned-lock panics on the others.
fn fatal(error: &crate::Error) {
    if matches!(error, crate::Error::OutOfMemory | crate::Error::DeviceLost) {
        eprintln!("Vulkan: {error}; the run cannot continue");
        if let Some(tell) = ON_FATAL.get() {
            tell(error);
        }
        std::process::exit(1);
    }
}

fn slot<T: Default>(items: &mut Vec<T>, index: u32) -> &mut T {
    let index = index as usize;
    if index >= items.len() {
        items.resize_with(index + 1, T::default);
    }
    &mut items[index]
}

struct Pipe {
    pipeline: pipeline::Pipeline,
    layout: Arc<Layout>,
}

struct Parts {
    device: Arc<Device>,
    layout: Arc<Layout>,
    module: Arc<ShaderModule>,
}

impl Parts {
    fn compile(self, desc: &PipelineDesc) -> crate::Result<Pipe> {
        let attributes: Vec<_> = desc
            .vertex
            .iter()
            .flat_map(|v| &v.attributes)
            .map(|a| pipeline::VertexAttribute {
                format: match a.format {
                    gfx::VertexFormat::Float32x4 => vk::Format::R32G32B32A32_SFLOAT,
                    gfx::VertexFormat::Float32x3 => vk::Format::R32G32B32_SFLOAT,
                    gfx::VertexFormat::Float32x2 => vk::Format::R32G32_SFLOAT,
                    gfx::VertexFormat::Unorm8x4 => vk::Format::R8G8B8A8_UNORM,
                },
                offset: a.offset,
                location: a.location,
            })
            .collect();
        let constants: Vec<(&str, f64)> = desc
            .constants
            .iter()
            .map(|(n, v)| (n.as_str(), *v))
            .collect();
        let native = GraphicsDesc {
            module: &self.module,
            vertex_entry: &desc.vertex_entry,
            fragment_entry: &desc.fragment_entry,
            constants: &constants,
            color_format: vk_format(desc.format),
            samples: desc.samples,
            write_mask: vk::ColorComponentFlags::from_raw(desc.write_mask & gfx::color_write::ALL),
            blend: desc.blend.map(|b| pipeline::Blend {
                color_src: blend_factor(b.color.src_factor),
                color_dst: blend_factor(b.color.dst_factor),
                color_op: blend_op(b.color.operation),
                alpha_src: blend_factor(b.alpha.src_factor),
                alpha_dst: blend_factor(b.alpha.dst_factor),
                alpha_op: blend_op(b.alpha.operation),
            }),
            logic_op: logic_op(desc.logic_op),
            depth: desc.depth.map(|d| pipeline::Depth {
                compare: compare(d.compare),
                write: d.write,
            }),
            dynamic_depth: false,
            vertex: desc.vertex.as_ref().map(|v| pipeline::VertexLayout {
                stride: v.stride,
                attributes: &attributes,
            }),
            layout: self.layout.pipeline,
        };
        let pipeline = pipeline::Pipeline::new(&self.device, &native, vk::PipelineCache::null())?;
        Ok(Pipe {
            pipeline,
            layout: self.layout,
        })
    }
}

enum Garbage {
    Image(Image),
    Sampler(vk::Sampler),
    Pipeline(pipeline::Pipeline),
    Buffer(Buffer),
}

impl Garbage {
    fn destroy(self, device: &Device) {
        match self {
            Self::Image(image) => image.destroy(device),
            // SAFETY: the graveyard only frees objects whose last use has completed.
            Self::Sampler(sampler) => unsafe { device.raw().destroy_sampler(sampler, None) },
            Self::Pipeline(pipeline) => pipeline.destroy(device),
            Self::Buffer(buffer) => buffer.destroy(device),
        }
    }
}

#[derive(Default)]
struct ReadSlotState {
    buffer: Option<Buffer>,
    size: u32,
    serial: Serial,
    state: Option<ReadState>,
    /// The token of the callback [`Backend::on_read`] registered.
    waiter: Option<u64>,
    taken: bool,
    /// The bytes of a ready slot in uncached memory, copied out once in bulk: byte-wise reads
    /// of uncached mappings (V3DV) are many times slower than one wide copy.
    copy: Vec<u8>,
}

#[derive(Default)]
struct Objects {
    textures: Ids<Texture>,
    images: Vec<Option<Image>>,
    samplers: Ids<Sampler>,
    sampler_handles: Vec<vk::Sampler>,
    shaders: Ids<Shader>,
    modules: Vec<Option<Arc<ShaderModule>>>,
    pipelines: Ids<Pipeline>,
    pipes: Vec<Option<Pipe>>,
    read_ids: Ids<ReadSlot>,
    reads: Vec<ReadSlotState>,
}

impl Objects {
    fn image(&mut self, id: Texture) -> &mut Image {
        assert!(self.textures.valid(id), "Vulkan gfx: invalid texture");
        self.images[id.index() as usize]
            .as_mut()
            .expect("Vulkan gfx: texture has no image")
    }

    fn pipe(&self, id: Pipeline) -> &Pipe {
        assert!(self.pipelines.valid(id), "Vulkan gfx: invalid pipeline");
        self.pipes[id.index() as usize]
            .as_ref()
            .expect("Vulkan gfx: pipeline was not created")
    }

    fn sampler(&self, id: Sampler) -> vk::Sampler {
        assert!(self.samplers.valid(id), "Vulkan gfx: invalid sampler");
        self.sampler_handles[id.index() as usize]
    }

    fn read(&mut self, id: ReadSlot) -> &mut ReadSlotState {
        assert!(self.read_ids.valid(id), "Vulkan gfx: invalid read slot");
        &mut self.reads[id.index() as usize]
    }
}

#[derive(Default)]
struct Frame {
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    serial: Serial,
    rings: [Vec<Buffer>; 4],
    params: Option<Buffer>,
    params_at: u64,
    pools: Vec<vk::DescriptorPool>,
    sets: u32,
    /// Draw descriptor sets written for this submission, by set layout and entries: a set is
    /// allocated and written once per distinct binding, not per `bind` record.
    written: HashMap<(vk::DescriptorSetLayout, Vec<Entry>), Bound>,
    read_ids: Vec<ReadSlot>,
    /// Objects freed by records of the list being encoded; free after its serial.
    garbage: Vec<Garbage>,
}

impl Frame {
    fn begin(&mut self, device: &Device) {
        checked(device.wait(self.serial));
        let raw = device.raw();
        if self.pool == vk::CommandPool::null() {
            self.pool = checked(device.create_command_pool(true));
            self.cmd = checked(device.begin_from_pool(self.pool));
        } else {
            // SAFETY: the frame's last submission has completed.
            unsafe {
                checked(
                    device.check(
                        raw.reset_command_pool(self.pool, vk::CommandPoolResetFlags::empty()),
                    ),
                );
                for &pool in &self.pools {
                    checked(device.check(
                        raw.reset_descriptor_pool(pool, vk::DescriptorPoolResetFlags::empty()),
                    ));
                }
            }
            checked(device.begin(self.cmd));
        }
        self.sets = 0;
        self.written.clear();
        self.params_at = 0;
        self.read_ids.clear();
    }

    fn ring(&self, ring: Ring, chunk: u32) -> vk::Buffer {
        self.rings[ring as usize][chunk as usize].handle
    }

    fn upload_rings(&mut self, device: &Device, list: &List, alignment: u64) {
        let usages = [
            vk::BufferUsageFlags::VERTEX_BUFFER,
            vk::BufferUsageFlags::INDEX_BUFFER,
            vk::BufferUsageFlags::UNIFORM_BUFFER,
            vk::BufferUsageFlags::TRANSFER_SRC,
        ];
        for ring in Ring::ALL {
            let buffers = &mut self.rings[ring as usize];
            for chunk in 0..list.host.chunks(ring) {
                let bytes = list.host.written(ring, chunk);
                let index = chunk as usize;
                let size = bytes.len() as u64;
                if index == buffers.len() {
                    buffers.push(checked(Buffer::new(
                        device,
                        size,
                        usages[ring as usize],
                        Class::Write,
                    )));
                } else if size > buffers[index].size {
                    let fresh = checked(Buffer::new(
                        device,
                        size,
                        usages[ring as usize],
                        Class::Write,
                    ));
                    // The frame's last submission, the only user of its rings, has completed.
                    std::mem::replace(&mut buffers[index], fresh).destroy(device);
                }
                if bytes.is_empty() {
                    continue;
                }
                let buffer = &mut buffers[index];
                buffer.bytes_mut()[..bytes.len()].copy_from_slice(bytes);
                checked(buffer.flush(device, 0, size));
            }
        }
        let mut size = 0;
        for record in list.reader() {
            let words = match record {
                Record::Fill(fill) => fill.params.len(),
                Record::Blit(blit) => blit.params_count as usize,
                Record::Copy(copy) => copy.params.len(),
                Record::Present(p) => p.params.as_slice().as_flattened().len(),
                _ => 0,
            };
            if words != 0 {
                size = params_range(size, words, alignment).1;
            }
        }
        if size != 0 && self.params.as_ref().is_none_or(|p| p.size < size) {
            if let Some(old) = self.params.take() {
                old.destroy(device);
            }
            self.params = Some(checked(Buffer::new(
                device,
                size,
                vk::BufferUsageFlags::UNIFORM_BUFFER,
                Class::Write,
            )));
        }
    }

    fn append_params(&mut self, words: &[u32], alignment: u64) -> vk::DescriptorBufferInfo {
        let (start, end) = params_range(self.params_at, words.len(), alignment);
        let params = self
            .params
            .as_mut()
            .expect("Vulkan gfx: parameter buffer is missing");
        for (bytes, word) in params.bytes_mut()[start as usize..end as usize]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(words)
        {
            bytes.copy_from_slice(&word.to_le_bytes());
        }
        self.params_at = end;
        vk::DescriptorBufferInfo {
            buffer: params.handle,
            offset: start,
            range: end - start,
        }
    }

    fn allocate_set(
        &mut self,
        device: &Device,
        layout: vk::DescriptorSetLayout,
    ) -> vk::DescriptorSet {
        let pool_index = (self.sets / SETS_PER_POOL) as usize;
        if pool_index == self.pools.len() {
            let sizes = [
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::UNIFORM_BUFFER,
                    descriptor_count: SETS_PER_POOL,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC,
                    descriptor_count: SETS_PER_POOL,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::SAMPLED_IMAGE,
                    descriptor_count: 17 * SETS_PER_POOL,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::SAMPLER,
                    descriptor_count: 16 * SETS_PER_POOL,
                },
            ];
            let info = vk::DescriptorPoolCreateInfo::default()
                .max_sets(SETS_PER_POOL)
                .pool_sizes(&sizes);
            self.pools.push(checked(device.patiently(|| {
                // SAFETY: a plain pool description.
                device.check(unsafe { device.raw().create_descriptor_pool(&info, None) })
            })));
        }
        let layouts = [layout];
        let info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.pools[pool_index])
            .set_layouts(&layouts);
        // SAFETY: the pool belongs to this frame, which no pending submission uses.
        let set = unsafe { device.raw().allocate_descriptor_sets(&info) };
        let set = match set {
            Err(
                code @ (vk::Result::ERROR_OUT_OF_POOL_MEMORY | vk::Result::ERROR_FRAGMENTED_POOL),
            ) => {
                panic!(
                    "Vulkan gfx: descriptor allocation from pool {pool_index} failed with {code:?}"
                )
            }
            other => checked(device.check(other))[0],
        };
        self.sets += 1;
        set
    }

    fn shutdown(&mut self, device: &Device) {
        let raw = device.raw();
        // SAFETY: the device is idle.
        unsafe {
            if self.pool != vk::CommandPool::null() {
                raw.destroy_command_pool(self.pool, None);
            }
            for &pool in &self.pools {
                raw.destroy_descriptor_pool(pool, None);
            }
        }
        for buffers in &mut self.rings {
            for buffer in buffers.drain(..) {
                buffer.destroy(device);
            }
        }
        if let Some(params) = self.params.take() {
            params.destroy(device);
        }
        for garbage in self.garbage.drain(..) {
            garbage.destroy(device);
        }
    }
}

fn params_range(at: u64, words: usize, alignment: u64) -> (u64, u64) {
    let start = at.next_multiple_of(alignment);
    (start, start + words as u64 * 4)
}

#[derive(Clone, Copy)]
struct Bound {
    set: vk::DescriptorSet,
    dynamic: bool,
}

/// The encoding state of one list.
struct Recorder<'a> {
    device: &'a Device,
    objects: &'a mut Objects,
    frame: &'a mut Frame,
    list: &'a List,
    alignment: u64,
    /// Command-buffer state already recorded, so repeated identical state is not re-emitted
    /// (V3DV rebuilds packets on the CPU for every dynamic-state or binding call).
    state: Recorded,
}

#[derive(Default)]
struct Recorded {
    scissor: Option<Rect>,
    viewport: Option<[u32; 6]>,
    bind: Option<(vk::PipelineLayout, vk::DescriptorSet, u32)>,
    vertices: Option<(vk::Buffer, u32)>,
    indices: Option<(vk::Buffer, u32)>,
}

impl Recorder<'_> {
    fn cmd(&self) -> vk::CommandBuffer {
        self.frame.cmd
    }

    fn view(&mut self, id: Texture, mip: u32, count: u32) -> vk::ImageView {
        checked(self.objects.image(id).cached_view(self.device, mip, count))
    }

    fn use_image(&mut self, id: Texture, mip: u32, count: u32, next: Use, read_old: bool) {
        let (device, cmd) = (self.device, self.frame.cmd);
        let image = self.objects.image(id);
        assert!(
            count != 0 && mip < image.levels && count <= image.levels - mip,
            "Vulkan gfx: mip range exceeds texture levels"
        );
        if read_old {
            for level in mip..mip + count {
                if image.tracker.uses[level as usize] != Use::Undefined {
                    continue;
                }
                image.use_mips(device, cmd, level, 1, Use::TransferDest);
                let range = vk::ImageSubresourceRange {
                    aspect_mask: image.aspect(),
                    base_mip_level: level,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                };
                // SAFETY: the mip is in TRANSFER_DST_OPTIMAL; recording is outside rendering.
                unsafe {
                    if image.aspect() == vk::ImageAspectFlags::DEPTH {
                        let value = vk::ClearDepthStencilValue {
                            depth: 0.0,
                            stencil: 0,
                        };
                        device.raw().cmd_clear_depth_stencil_image(
                            cmd,
                            image.handle,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            &value,
                            &[range],
                        );
                    } else {
                        let value = vk::ClearColorValue { float32: [0.0; 4] };
                        device.raw().cmd_clear_color_image(
                            cmd,
                            image.handle,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            &value,
                            &[range],
                        );
                    }
                }
            }
        }
        image.use_mips(device, cmd, mip, count, next);
    }

    fn samples(&mut self, entries: &[Entry]) {
        for entry in entries.iter().filter(|e| e.kind == EntryKind::Texture) {
            let id = Texture::from_word(entry.id);
            let levels = self.objects.image(id).levels;
            assert!(
                entry.a < levels,
                "Vulkan gfx: sampled mip starts outside the texture"
            );
            let count = if entry.b == 0 {
                levels - entry.a
            } else {
                entry.b
            };
            self.use_image(id, entry.a, count, Use::Sampled, true);
        }
    }

    fn begin_pass(&mut self, pass: &PassDesc) -> Rect {
        self.begin_pass_discarding(pass, false)
    }

    /// As [`Self::begin_pass`]; with `discard_colour` a cleared colour attachment starts
    /// undefined instead, for a pass that writes every pixel it keeps.
    fn begin_pass_discarding(&mut self, pass: &PassDesc, discard_colour: bool) -> Rect {
        let area = self.start_rendering(pass, discard_colour);
        self.scissor(area);
        self.viewport([0.0, 0.0, area.width as f32, area.height as f32, 0.0, 1.0]);
        area
    }

    fn start_rendering(&mut self, pass: &PassDesc, discard_colour: bool) -> Rect {
        self.use_image(
            pass.colour,
            pass.colour_mip,
            1,
            Use::ColorAttachment,
            pass.colour_start == Start::Load,
        );
        let extent = self.objects.image(pass.colour).mip_size(pass.colour_mip);
        let colour_view = self.view(pass.colour, pass.colour_mip, 1);
        let c = pass.clear_colour;
        let mut colour = [attachment(
            colour_view,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            pass.colour_start,
            vk::ClearValue {
                color: vk::ClearColorValue {
                    float32: [c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32],
                },
            },
        )];
        if discard_colour && pass.colour_start == Start::Clear {
            colour[0] = colour[0].load_op(vk::AttachmentLoadOp::DONT_CARE);
        }
        let depth = if pass.depth.is_none() {
            None
        } else {
            self.use_image(
                pass.depth,
                0,
                1,
                Use::DepthAttachment,
                pass.depth_start == Start::Load,
            );
            let view = self.view(pass.depth, 0, 1);
            Some(attachment(
                view,
                vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                pass.depth_start,
                vk::ClearValue {
                    depth_stencil: vk::ClearDepthStencilValue {
                        depth: pass.clear_depth,
                        stencil: 0,
                    },
                },
            ))
        };
        let area = Rect::sized(extent.width, extent.height);
        let limited = if pass.area.is_empty() {
            area
        } else {
            pass.area
        };
        let mut info = vk::RenderingInfo::default()
            .render_area(rect(limited))
            .layer_count(1)
            .color_attachments(&colour);
        if let Some(depth) = depth.as_ref() {
            info = info.depth_attachment(depth);
        }
        self.device.cmd_begin_rendering(self.cmd(), &info);
        area
    }

    fn scissor(&mut self, area: Rect) {
        if self.state.scissor == Some(area) {
            return;
        }
        self.state.scissor = Some(area);
        // SAFETY: recording inside a command buffer this frame owns.
        unsafe {
            self.device
                .raw()
                .cmd_set_scissor(self.cmd(), 0, &[rect(area)])
        };
    }

    fn viewport(&mut self, v: [f32; 6]) {
        let bits = v.map(f32::to_bits);
        if self.state.viewport == Some(bits) {
            return;
        }
        self.state.viewport = Some(bits);
        let viewport = resource::viewport_at(v[0], v[1], v[2], v[3], v[4], v[5]);
        // SAFETY: as above.
        unsafe {
            self.device
                .raw()
                .cmd_set_viewport(self.cmd(), 0, &[viewport])
        };
    }

    fn descriptor_set(
        &mut self,
        layout: &Layout,
        entries: &[Entry],
        params: Option<vk::DescriptorBufferInfo>,
    ) -> Bound {
        let set = self.frame.allocate_set(self.device, layout.set);
        let mut images = Vec::with_capacity(entries.len());
        let mut buffers = Vec::with_capacity(entries.len());
        for entry in entries {
            match entry.kind {
                EntryKind::Texture => {
                    let id = Texture::from_word(entry.id);
                    let levels = self.objects.image(id).levels;
                    let count = if entry.b == 0 {
                        levels - entry.a
                    } else {
                        entry.b
                    };
                    let view = self.view(id, entry.a, count);
                    images.push(vk::DescriptorImageInfo {
                        sampler: vk::Sampler::null(),
                        image_view: view,
                        image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    });
                }
                EntryKind::Sampler => images.push(vk::DescriptorImageInfo {
                    sampler: self.objects.sampler(Sampler::from_word(entry.id)),
                    image_view: vk::ImageView::null(),
                    image_layout: vk::ImageLayout::UNDEFINED,
                }),
                EntryKind::Uniform => buffers.push(vk::DescriptorBufferInfo {
                    buffer: self.frame.ring(Ring::Uniform, entry.a),
                    offset: 0,
                    range: u64::from(entry.b),
                }),
                EntryKind::Params => {
                    buffers.push(params.expect("Vulkan gfx: parameter binding has no data"))
                }
            }
        }
        let (mut image_at, mut buffer_at, mut dynamic) = (0, 0, false);
        let writes: Vec<_> = entries
            .iter()
            .map(|entry| {
                let write = vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(entry.binding);
                match entry.kind {
                    EntryKind::Texture | EntryKind::Sampler => {
                        let ty = if entry.kind == EntryKind::Texture {
                            vk::DescriptorType::SAMPLED_IMAGE
                        } else {
                            vk::DescriptorType::SAMPLER
                        };
                        image_at += 1;
                        write
                            .descriptor_type(ty)
                            .image_info(std::slice::from_ref(&images[image_at - 1]))
                    }
                    EntryKind::Uniform | EntryKind::Params => {
                        let ty = if entry.kind == EntryKind::Uniform {
                            dynamic = true;
                            vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC
                        } else {
                            vk::DescriptorType::UNIFORM_BUFFER
                        };
                        buffer_at += 1;
                        write
                            .descriptor_type(ty)
                            .buffer_info(std::slice::from_ref(&buffers[buffer_at - 1]))
                    }
                }
            })
            .collect();
        // SAFETY: the set was allocated from this frame's pool and no submission uses it yet.
        unsafe { self.device.raw().update_descriptor_sets(&writes, &[]) };
        Bound { set, dynamic }
    }

    fn bind(&mut self, layout: vk::PipelineLayout, bound: Bound, offset: u32) {
        let offset = if bound.dynamic { offset } else { 0 };
        if self.state.bind == Some((layout, bound.set, offset)) {
            return;
        }
        self.state.bind = Some((layout, bound.set, offset));
        let offsets = [offset];
        // SAFETY: the set matches the layout of the bound pipeline.
        unsafe {
            self.device.raw().cmd_bind_descriptor_sets(
                self.cmd(),
                vk::PipelineBindPoint::GRAPHICS,
                layout,
                0,
                &[bound.set],
                &offsets[..usize::from(bound.dynamic)],
            );
        }
    }

    fn utility(&mut self, id: Pipeline, entries: &[Entry], words: &[u32]) {
        let pipe = self.objects.pipe(id);
        let (handle, layout) = (pipe.pipeline.handle, Arc::clone(&pipe.layout));
        // SAFETY: recording inside rendering with a pipeline of matching formats.
        unsafe {
            self.device
                .raw()
                .cmd_bind_pipeline(self.cmd(), vk::PipelineBindPoint::GRAPHICS, handle)
        };
        if !entries.is_empty() {
            let params =
                (!words.is_empty()).then(|| self.frame.append_params(words, self.alignment));
            let bound = self.descriptor_set(&layout, entries, params);
            self.bind(layout.pipeline, bound, 0);
        }
        // SAFETY: a full-target triangle without vertex buffers.
        unsafe { self.device.raw().cmd_draw(self.cmd(), 3, 1, 0, 0) };
    }

    #[allow(clippy::too_many_arguments)]
    fn blit(
        &mut self,
        target: Texture,
        mip: u32,
        pipeline: Pipeline,
        entries: &[Entry],
        words: &[u32],
        viewport: Option<[f32; 4]>,
    ) {
        self.samples(entries);
        let mut pass = PassDesc::load(target, Texture::NONE);
        pass.colour_mip = mip;
        pass.colour_start = Start::Clear;
        pass.clear_colour = [0.0, 0.0, 0.0, 1.0];
        // Blit pipelines neither discard nor blend, and their triangle covers the viewport.
        // V3DV clears a whole attachment with an extra full-target draw, so clear only the
        // bars outside the pixels the viewport covers entirely; the draw writes the rest.
        let area = self.begin_pass_discarding(&pass, true);
        let bars = viewport.map_or_else(Vec::new, |v| bars(area, v));
        if !bars.is_empty() {
            let clear = [vk::ClearAttachment {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                color_attachment: 0,
                clear_value: vk::ClearValue {
                    color: vk::ClearColorValue {
                        float32: [0.0, 0.0, 0.0, 1.0],
                    },
                },
            }];
            let rects: Vec<_> = bars
                .iter()
                .map(|&r| vk::ClearRect {
                    rect: rect(r),
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .collect();
            // SAFETY: inside the pass begun above, on its colour attachment.
            unsafe {
                self.device
                    .raw()
                    .cmd_clear_attachments(self.cmd(), &clear, &rects)
            };
        }
        if let Some(v) = viewport {
            self.viewport([v[0], v[1], v[2], v[3], 0.0, 1.0]);
        }
        self.utility(pipeline, entries, words);
        self.device.cmd_end_rendering(self.cmd());
    }

    fn region(
        &mut self,
        id: Texture,
        mip: u32,
        r: Rect,
        offset: u32,
        stride: u32,
    ) -> vk::BufferImageCopy {
        let image = self.objects.image(id);
        assert!(
            image.samples == 1,
            "Vulkan gfx: buffer copies require single-sampled textures"
        );
        vk::BufferImageCopy {
            buffer_offset: u64::from(offset),
            buffer_row_length: stride / 4,
            buffer_image_height: 0,
            image_subresource: image.layers_at(mip),
            image_offset: offset3(r.x, r.y),
            image_extent: vk::Extent3D {
                width: r.width,
                height: r.height,
                depth: 1,
            },
        }
    }

    fn read(&mut self, read: &gfx::Read) {
        let state = self.objects.read(read.slot);
        match state.state {
            Some(ReadState::Failed) => return,
            Some(ReadState::Pending) => panic!("Vulkan gfx: a read slot is already pending"),
            _ => {}
        }
        let capacity = state.size as usize;
        let buffer = state
            .buffer
            .as_ref()
            .map(|b| b.handle)
            .expect("Vulkan gfx: read slot has no buffer");
        let image = self.objects.image(read.texture);
        let r = read.rect;
        assert!(
            image.usage.copy_source && image.contains(read.mip, r.x, r.y, r.width, r.height),
            "Vulkan gfx: read rectangle or usage is invalid"
        );
        let depth = image.aspect() == vk::ImageAspectFlags::DEPTH;
        assert_eq!(
            depth,
            read.aspect == gfx::Aspect::Depth,
            "Vulkan gfx: read aspect does not match the image"
        );
        let extent = image.mip_size(read.mip);
        assert!(
            !depth
                || (r.x == 0 && r.y == 0 && r.width == extent.width && r.height == extent.height),
            "Vulkan gfx: depth read must cover the full mip"
        );
        assert!(
            read.bytes_per_row.is_multiple_of(256),
            "Vulkan gfx: read-back pitch must be aligned to 256 bytes"
        );
        transfer_size(r, read.offset, read.bytes_per_row, capacity);
        self.use_image(read.texture, read.mip, 1, Use::TransferSource, true);
        let region = self.region(read.texture, read.mip, r, read.offset, read.bytes_per_row);
        let handle = self.objects.image(read.texture).handle;
        // SAFETY: the image is in TRANSFER_SRC_OPTIMAL and the region fits the buffer.
        unsafe {
            self.device.raw().cmd_copy_image_to_buffer(
                self.cmd(),
                handle,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                buffer,
                &[region],
            );
        }
        barrier::host_read(self.device, self.cmd(), buffer, capacity as u64);
        self.frame.read_ids.push(read.slot);
    }

    fn upload(&mut self, upload: &gfx::Upload) {
        let image = self.objects.image(upload.texture);
        let r = upload.rect;
        assert!(
            image.usage.copy_dest && image.contains(upload.level, r.x, r.y, r.width, r.height),
            "Vulkan gfx: upload rectangle or usage is invalid"
        );
        assert!(
            image.aspect() == vk::ImageAspectFlags::COLOR,
            "Vulkan gfx: uploads require a colour image"
        );
        let extent = image.mip_size(upload.level);
        let partial = r.x != 0 || r.y != 0 || r.width != extent.width || r.height != extent.height;
        transfer_size(
            r,
            upload.offset,
            upload.bytes_per_row,
            self.list.host.written(Ring::Upload, upload.chunk).len(),
        );
        self.use_image(upload.texture, upload.level, 1, Use::TransferDest, partial);
        let region = self.region(
            upload.texture,
            upload.level,
            r,
            upload.offset,
            upload.bytes_per_row,
        );
        let handle = self.objects.image(upload.texture).handle;
        let source = self.frame.ring(Ring::Upload, upload.chunk);
        // SAFETY: the mip is in TRANSFER_DST_OPTIMAL and the region lies in the ring chunk.
        unsafe {
            self.device.raw().cmd_copy_buffer_to_image(
                self.cmd(),
                source,
                handle,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn copy_area(
        &mut self,
        source: Texture,
        source_mip: u32,
        dest: Texture,
        dest_mip: u32,
        width: u32,
        height: u32,
    ) {
        let (src_handle, src_format, src_samples, src_layers) = {
            let src = self.objects.image(source);
            assert!(
                src.usage.copy_source && src.contains(source_mip, 0, 0, width, height),
                "Vulkan gfx: copy source is invalid"
            );
            (
                src.handle,
                src.format,
                src.samples,
                src.layers_at(source_mip),
            )
        };
        let dst = self.objects.image(dest);
        assert!(
            !(src_handle == dst.handle && source_mip == dest_mip),
            "Vulkan gfx: image copies cannot alias the same mip"
        );
        assert!(
            src_format == dst.format && src_samples == dst.samples,
            "Vulkan gfx: image copy formats and sample counts must match"
        );
        assert!(
            dst.usage.copy_dest && dst.contains(dest_mip, 0, 0, width, height),
            "Vulkan gfx: copy destination is invalid"
        );
        let extent = dst.mip_size(dest_mip);
        let (dst_handle, dst_layers) = (dst.handle, dst.layers_at(dest_mip));
        self.use_image(source, source_mip, 1, Use::TransferSource, true);
        self.use_image(
            dest,
            dest_mip,
            1,
            Use::TransferDest,
            width != extent.width || height != extent.height,
        );
        let region = vk::ImageCopy {
            src_subresource: src_layers,
            src_offset: vk::Offset3D::default(),
            dst_subresource: dst_layers,
            dst_offset: vk::Offset3D::default(),
            extent: vk::Extent3D {
                width,
                height,
                depth: 1,
            },
        };
        // SAFETY: both mips are in their transfer layouts.
        unsafe {
            self.device.raw().cmd_copy_image(
                self.cmd(),
                src_handle,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                dst_handle,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
            );
        }
    }
}

/// The draw state inside one pass (Zig `Draw`).
#[derive(Default)]
struct DrawState {
    pipeline: Option<Pipeline>,
    entries: Vec<Entry>,
    layout: Option<vk::PipelineLayout>,
    bound: Option<Bound>,
    offset: u32,
    scissor_empty: bool,
    viewport_empty: bool,
}

impl DrawState {
    fn set(&mut self, rec: &mut Recorder<'_>, id: Pipeline) {
        if self.pipeline != Some(id) {
            let handle = rec.objects.pipe(id).pipeline.handle;
            // SAFETY: recording inside rendering; formats match the pass (reference profile).
            unsafe {
                rec.device.raw().cmd_bind_pipeline(
                    rec.cmd(),
                    vk::PipelineBindPoint::GRAPHICS,
                    handle,
                )
            };
            self.pipeline = Some(id);
        }
    }

    fn draw(&mut self, rec: &mut Recorder<'_>, first: u32, count: u32, indexed: bool) {
        if self.scissor_empty || self.viewport_empty || count == 0 {
            return;
        }
        let id = self.pipeline.expect("Vulkan gfx: draw without a pipeline");
        if !self.entries.is_empty() {
            let layout = Arc::clone(&rec.objects.pipe(id).layout);
            if self.layout != Some(layout.pipeline) || self.bound.is_none() {
                let key = (layout.set, std::mem::take(&mut self.entries));
                let bound = match rec.frame.written.get(&key) {
                    Some(&bound) => bound,
                    None => {
                        let bound = rec.descriptor_set(&layout, &key.1, None);
                        rec.frame.written.insert(key.clone(), bound);
                        bound
                    }
                };
                self.bound = Some(bound);
                self.entries = key.1;
                self.layout = Some(layout.pipeline);
            }
            rec.bind(
                layout.pipeline,
                self.bound.expect("bound above"),
                self.offset,
            );
        }
        // SAFETY: vertex and index buffers were bound by the batch's geometry record.
        unsafe {
            if indexed {
                rec.device
                    .raw()
                    .cmd_draw_indexed(rec.cmd(), count, 1, first, 0, 0);
            } else {
                rec.device.raw().cmd_draw(rec.cmd(), count, 1, first, 0);
            }
        }
    }
}

fn attachment(
    view: vk::ImageView,
    layout: vk::ImageLayout,
    start: Start,
    clear: vk::ClearValue,
) -> vk::RenderingAttachmentInfo<'static> {
    vk::RenderingAttachmentInfo::default()
        .image_view(view)
        .image_layout(layout)
        .load_op(if start == Start::Load {
            vk::AttachmentLoadOp::LOAD
        } else {
            vk::AttachmentLoadOp::CLEAR
        })
        // The reference profile stores attachments even when the list permits discarding.
        .store_op(vk::AttachmentStoreOp::STORE)
        .clear_value(clear)
}

/// The parts of `area` outside the pixels `viewport` covers entirely: up to four bars.
fn bars(area: Rect, [x, y, w, h]: [f32; 4]) -> Vec<Rect> {
    let clamp = |value: f32, limit: u32| value.clamp(0.0, limit as f32) as u32;
    let (width, height) = (area.width, area.height);
    let left = clamp(x.ceil(), width);
    let top = clamp(y.ceil(), height);
    let right = clamp((x + w).floor(), width).max(left);
    let bottom = clamp((y + h).floor(), height).max(top);
    if left == right || top == bottom {
        return vec![area];
    }
    let mut bars = Vec::with_capacity(4);
    let mut push = |x, y, width, height| {
        if width > 0 && height > 0 {
            bars.push(Rect {
                x,
                y,
                width,
                height,
            });
        }
    };
    push(0, 0, width, top);
    push(0, bottom, width, height - bottom);
    push(0, top, left, bottom - top);
    push(right, top, width - right, bottom - top);
    bars
}

fn offset3(x: u32, y: u32) -> vk::Offset3D {
    vk::Offset3D {
        x: i32::try_from(x).expect("Vulkan gfx: X exceeds i32"),
        y: i32::try_from(y).expect("Vulkan gfx: Y exceeds i32"),
        z: 0,
    }
}

fn rect(r: Rect) -> vk::Rect2D {
    let o = offset3(r.x, r.y);
    vk::Rect2D {
        offset: vk::Offset2D { x: o.x, y: o.y },
        extent: vk::Extent2D {
            width: r.width,
            height: r.height,
        },
    }
}

fn transfer_size(r: Rect, offset: u32, stride: u32, capacity: usize) {
    assert!(
        offset.is_multiple_of(4) && stride.is_multiple_of(4),
        "Vulkan gfx: unaligned transfer"
    );
    let row = u64::from(r.width) * 4;
    assert!(
        u64::from(stride) >= row,
        "Vulkan gfx: transfer pitch is shorter than the image row"
    );
    let bytes = u64::from(stride) * u64::from(r.height - 1) + row;
    assert!(
        u64::from(offset) <= capacity as u64 && bytes <= capacity as u64 - u64::from(offset),
        "Vulkan gfx: transfer exceeds the buffer range"
    );
}

fn vk_format(format: Format) -> vk::Format {
    match format {
        Format::Rgba8 => vk::Format::R8G8B8A8_UNORM,
        Format::Bgra8 => vk::Format::B8G8R8A8_UNORM,
        Format::Depth32f => vk::Format::D32_SFLOAT,
        Format::Rgba8Srgb => vk::Format::R8G8B8A8_SRGB,
    }
}

fn compare(value: gfx::CompareFunction) -> vk::CompareOp {
    // Both enumerations run never, less, equal, less-equal, greater, not-equal, greater-equal, always.
    vk::CompareOp::from_raw(value as i32)
}

fn blend_factor(value: gfx::BlendFactor) -> vk::BlendFactor {
    use gfx::BlendFactor as B;
    use vk::BlendFactor as V;
    match value {
        B::Zero => V::ZERO,
        B::One => V::ONE,
        B::Src => V::SRC_COLOR,
        B::OneMinusSrc => V::ONE_MINUS_SRC_COLOR,
        B::Dst => V::DST_COLOR,
        B::OneMinusDst => V::ONE_MINUS_DST_COLOR,
        B::SrcAlpha => V::SRC_ALPHA,
        B::OneMinusSrcAlpha => V::ONE_MINUS_SRC_ALPHA,
        B::DstAlpha => V::DST_ALPHA,
        B::OneMinusDstAlpha => V::ONE_MINUS_DST_ALPHA,
        B::Src1Alpha => V::SRC1_ALPHA,
        B::OneMinusSrc1Alpha => V::ONE_MINUS_SRC1_ALPHA,
    }
}

fn blend_op(value: gfx::BlendOperation) -> vk::BlendOp {
    // Add, subtract, reverse subtract, min, max in both.
    vk::BlendOp::from_raw(value as i32)
}

/// Vulkan numbers the operations as GX does; 0, GX's clear, stands for none.
fn logic_op(operation: u8) -> Option<vk::LogicOp> {
    (operation != 0).then(|| vk::LogicOp::from_raw(operation.into()))
}

fn layout_binding(binding: &Binding) -> LayoutBinding {
    let kind = match binding.ty {
        BindingType::Texture { .. } => BindingKind::SampledImage,
        BindingType::Sampler => BindingKind::Sampler,
        BindingType::Uniform { dynamic: true } => BindingKind::DynamicUniform,
        BindingType::Uniform { dynamic: false } => BindingKind::Uniform,
    };
    LayoutBinding {
        binding: binding.binding,
        kind,
        stages: vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
    }
}

enum Release {
    Texture(Texture),
    Sampler(Sampler),
    Pipeline(Pipeline),
}

/// Catches the errors of the thread that opened it. The presentation thread shares the back
/// end, and an object it could not make must end the run rather than settle a scope the
/// graphics thread has open: nobody would tell the presentation thread that it is missing.
struct Scope {
    thread: ThreadId,
    filter: ErrorFilter,
    status: Status,
    message: String,
}

#[derive(Default)]
struct Scopes(Vec<Scope>);

impl Scopes {
    fn push(&mut self, thread: ThreadId, filter: ErrorFilter) {
        self.0.push(Scope {
            thread,
            filter,
            status: Status::Ok,
            message: String::new(),
        });
    }

    fn pop(&mut self, thread: ThreadId) -> Option<Scope> {
        let last = self.0.iter().rposition(|scope| scope.thread == thread)?;
        Some(self.0.remove(last))
    }

    /// Whether a scope of `thread` takes the error. Each keeps its first.
    fn catch(&mut self, thread: ThreadId, status: Status, message: &str) -> bool {
        let scope = self.0.iter_mut().rev().find(|scope| {
            scope.thread == thread
                && matches!(
                    (scope.filter, status),
                    (ErrorFilter::Validation, Status::Validation)
                        | (ErrorFilter::OutOfMemory, Status::OutOfMemory)
                        | (ErrorFilter::Internal, Status::Internal)
                )
        });
        if let Some(scope) = scope {
            if scope.status == Status::Ok {
                scope.status = status;
                scope.message = message.into();
            }
            return true;
        }
        false
    }
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// The gfx callbacks registered on this thread. They need not
    /// be `Send`, so each runs on the thread that registered it, at that thread's next poll.
    static CALLBACKS: RefCell<HashMap<u64, Settled>> = RefCell::new(HashMap::new());
}

fn register(settled: Settled) -> u64 {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    CALLBACKS.with_borrow_mut(|callbacks| callbacks.insert(token, settled));
    token
}

fn settled_ok() -> Settlement {
    Settlement {
        status: Status::Ok,
        value: 0,
        message: String::new(),
    }
}

/// The Vulkan implementation of [`gfx::Backend`]: a shared handle to one device's executor.
/// Clones share the state, across threads too (the desktop presenter thread). Callbacks run on
/// the thread that registered them, outside the lock.
#[derive(Clone)]
pub struct Vulkan(Arc<Mutex<Inner>>);

// The desktop presenter thread shares the handle.
const _: fn() = || {
    fn shared<T: Send + Sync>() {}
    shared::<Vulkan>();
};

struct Inner {
    device: Arc<Device>,
    objects: Objects,
    layouts: HashMap<Vec<Binding>, Arc<Layout>>,
    frames: [Frame; FLIGHT],
    next_frame: usize,
    last_serial: Serial,
    releases: Vec<Release>,
    graveyard: Vec<(Serial, Garbage)>,
    /// `on_submitted_work_done` tokens and the serial each waits for.
    notices: Vec<(Serial, u64)>,
    /// Settled tokens whose callbacks belong to a thread that has not polled since.
    ready: Vec<(u64, Settlement)>,
    scopes: Scopes,
    surface: [u32; 2],
    /// Released surface textures of that size, each free after its serial. One is made for
    /// every shown picture otherwise, and each is as large as the window.
    spare_surfaces: Vec<(Serial, Image)>,
    dump_spirv: Option<PathBuf>,
}

impl Vulkan {
    pub fn new(device: Arc<Device>) -> Self {
        Self(Arc::new(Mutex::new(Inner {
            device,
            objects: Objects::default(),
            layouts: HashMap::new(),
            frames: Default::default(),
            next_frame: 0,
            last_serial: 0,
            releases: Vec::new(),
            graveyard: Vec::new(),
            notices: Vec::new(),
            ready: Vec::new(),
            scopes: Scopes::default(),
            surface: [0, 0],
            spare_surfaces: Vec::new(),
            dump_spirv: None,
        })))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().expect("Vulkan gfx state")
    }

    pub fn device(&self) -> Arc<Device> {
        Arc::clone(&self.lock().device)
    }

    /// Writes every shader module created from now on into `directory` (replay `--dump-spirv`).
    pub fn dump_spirv(&self, directory: PathBuf) {
        self.lock().dump_spirv = Some(directory);
    }

    /// Sets the size of the offscreen surface texture (`acquire_surface`).
    pub fn configure_surface(&self, width: u32, height: u32) {
        let mut inner = self.lock();
        if inner.surface != [width, height] {
            inner.surface = [width, height];
            let old = std::mem::take(&mut inner.spare_surfaces);
            inner.graveyard.extend(
                old.into_iter()
                    .map(|(serial, image)| (serial, Garbage::Image(image))),
            );
        }
    }

    /// Runs `f` on the image behind a texture, for the presenter.
    pub fn with_image<R>(&self, id: Texture, f: impl FnOnce(&mut Image) -> R) -> R {
        f(self.lock().objects.image(id))
    }

    /// Shows the surface texture `id` (from [`Backend::acquire_surface`], drawn by a list
    /// already submitted) in `presenter`'s window: acquires a swapchain image, copies the
    /// picture in and presents. Runs on the presenting thread. `Ok(false)` means the window
    /// has no image now (minimised, resizing, or both slots still busy): skip the field.
    pub fn present_surface(
        &self,
        presenter: &mut crate::presenter::Presenter,
        id: Texture,
    ) -> crate::Result<bool> {
        let size = {
            let mut inner = self.lock();
            let image = inner.objects.image(id);
            [image.width, image.height]
        };
        // A waiting presenter blocks here: not under the lock, so recording goes on.
        if !presenter.acquire(size)? {
            return Ok(false);
        }
        let mut inner = self.lock();
        let presented = presenter.present(inner.objects.image(id));
        // The copy reads the surface until its serial: a release after this waits for it. It may
        // have been submitted even when presenting it failed.
        inner.last_serial = inner.device.submitted();
        presented.map(|_| true)
    }

    /// Delivers finished work and runs this thread's settled callbacks, outside the lock.
    fn drain(&self) {
        let mut runnable = Vec::new();
        {
            let mut inner = self.lock();
            let done = inner.completed();
            inner.deliver(done);
            CALLBACKS.with_borrow_mut(|callbacks| {
                inner.ready.retain_mut(|(token, settlement)| {
                    let Some(settled) = callbacks.remove(token) else {
                        return true;
                    };
                    runnable.push((settled, std::mem::replace(settlement, settled_ok())));
                    false
                });
            });
        }
        for (settled, settlement) in runnable {
            settled(settlement);
        }
    }
}

impl Inner {
    fn report(&mut self, error: &crate::Error) {
        let status = match error {
            crate::Error::OutOfMemory => Status::OutOfMemory,
            crate::Error::Invalid(_) | crate::Error::Unsupported(_) => Status::Validation,
            _ => Status::Internal,
        };
        let message = error.to_string();
        if self
            .scopes
            .catch(std::thread::current().id(), status, &message)
        {
            return;
        }
        fatal(error);
        eprintln!("Vulkan gfx: {message}");
    }

    fn new_image(&mut self, desc: &TextureDesc) -> crate::Result<Image> {
        let roles = desc.roles;
        Image::new(
            &self.device,
            &ImageDesc {
                width: desc.width,
                height: desc.height,
                levels: desc.levels,
                samples: desc.samples,
                format: vk_format(desc.format),
                usage: ImageUsage {
                    target: roles.contains(gfx::Roles::TARGET),
                    sampled: roles.contains(gfx::Roles::SAMPLED),
                    copy_source: roles.contains(gfx::Roles::COPY_SOURCE),
                    copy_dest: roles.contains(gfx::Roles::COPY_DEST),
                },
            },
        )
    }

    fn layout(&mut self, bindings: &[Binding]) -> crate::Result<Arc<Layout>> {
        if let Some(layout) = self.layouts.get(bindings) {
            return Ok(Arc::clone(layout));
        }
        let native: Vec<_> = bindings.iter().map(layout_binding).collect();
        let layout = Arc::new(Layout::new(&self.device, &native)?);
        self.layouts.insert(bindings.to_vec(), Arc::clone(&layout));
        Ok(layout)
    }

    /// What a pipeline is made of besides its description. The caller compiles it, so it need
    /// not hold the lock meanwhile.
    fn parts(&mut self, desc: &PipelineDesc) -> crate::Result<Parts> {
        assert!(
            self.objects.shaders.valid(desc.shader),
            "Vulkan gfx: invalid shader"
        );
        Ok(Parts {
            device: Arc::clone(&self.device),
            layout: self.layout(&desc.bindings)?,
            module: Arc::clone(
                self.objects.modules[desc.shader.index() as usize]
                    .as_ref()
                    .expect("live shader"),
            ),
        })
    }

    fn finish_pipeline(&mut self, compiled: crate::Result<Pipe>) -> Pipeline {
        match compiled {
            Ok(pipe) => {
                let id = self.objects.pipelines.alloc();
                *slot(&mut self.objects.pipes, id.index()) = Some(pipe);
                id
            }
            Err(error) => {
                self.report(&error);
                Pipeline::NONE
            }
        }
    }

    fn deliver(&mut self, done: Serial) {
        for read in &mut self.objects.reads {
            if read.state != Some(ReadState::Pending) || read.serial > done {
                continue;
            }
            let buffer = read
                .buffer
                .as_ref()
                .expect("pending read slot has a buffer");
            read.state = Some(
                match buffer.invalidate(&self.device, 0, u64::from(read.size)) {
                    Ok(()) => {
                        if !buffer.allocation.cached {
                            read.copy.clear();
                            read.copy
                                .extend_from_slice(&buffer.bytes()[..read.size as usize]);
                        }
                        ReadState::Ready
                    }
                    Err(error) => {
                        eprintln!("Vulkan gfx: {error}");
                        ReadState::Failed
                    }
                },
            );
            if let Some(token) = read.waiter.take() {
                self.ready.push((token, settled_ok()));
            }
        }
        while self
            .notices
            .first()
            .is_some_and(|(serial, _)| *serial <= done)
        {
            let (_, token) = self.notices.remove(0);
            self.ready.push((token, settled_ok()));
        }
        self.bury(done);
    }

    /// Destroys the graveyard's objects whose last use completed by `done`. Runs on every
    /// submission as well as on polls, so a run that never polls (a window showing fields
    /// with no guest reads) still frees each field's surface texture.
    fn bury(&mut self, done: Serial) {
        let mut index = 0;
        while index < self.graveyard.len() {
            if self.graveyard[index].0 <= done {
                self.graveyard.swap_remove(index).1.destroy(&self.device);
            } else {
                index += 1;
            }
        }
    }

    fn free_texture(&mut self, id: Texture) -> Garbage {
        assert!(
            self.objects.textures.valid(id),
            "Vulkan gfx: invalid texture"
        );
        let image = self.objects.images[id.index() as usize]
            .take()
            .expect("Vulkan gfx: texture has no image");
        self.objects.textures.release(id);
        Garbage::Image(image)
    }
}

impl Inner {
    fn caps(&self) -> Caps {
        let limits = self.device.limits();
        let features = self.device.features();
        let counts = limits.framebuffer_color_sample_counts
            & limits.framebuffer_depth_sample_counts
            & limits.sampled_image_color_sample_counts;
        Caps {
            sample_counts: if features.sample_rate_shading {
                (counts.as_raw() & 15) as u8
            } else {
                1
            },
            logic_op: features.logic_op,
            dual_source_blend: features.dual_source_blend,
            early_fragment_tests: true,
            // Pipelines carry their depth state: PipelineDesc has no dynamic-depth switch yet.
            separate_depth_state: false,
            depthless_passes: false,
            frames_in_flight: FLIGHT as u8,
            uniform_alignment: self.limit(Limit::UniformAlignment) as u16,
            max_texture_size: self.limit(Limit::MaxTextureSize),
            sample_rate_shading: features.sample_rate_shading,
            ..Caps::default()
        }
    }

    fn limit(&self, which: Limit) -> u32 {
        let limits = self.device.limits();
        match which {
            Limit::MaxTextureSize => limits.max_image_dimension2_d,
            Limit::UniformAlignment => limits.min_uniform_buffer_offset_alignment as u32,
        }
    }

    fn create_texture(&mut self, desc: &TextureDesc) -> Texture {
        match self.new_image(desc) {
            Ok(image) => {
                let id = self.objects.textures.alloc();
                *slot(&mut self.objects.images, id.index()) = Some(image);
                id
            }
            Err(error) => {
                self.report(&error);
                Texture::NONE
            }
        }
    }

    fn release_texture(&mut self, id: Texture, _destroy: bool) {
        if !id.is_none() {
            self.releases.push(Release::Texture(id));
        }
    }

    fn surface_format(&self) -> Option<Format> {
        (self.surface[0] != 0 && self.surface[1] != 0).then_some(Format::Bgra8)
    }

    fn acquire_surface(&mut self) -> Texture {
        let format = self.surface_format().expect("no Vulkan surface");
        let done = self.completed();
        if let Some(index) = (self.spare_surfaces.iter()).position(|(serial, _)| *serial <= done) {
            let (_, image) = self.spare_surfaces.swap_remove(index);
            let id = self.objects.textures.alloc();
            *slot(&mut self.objects.images, id.index()) = Some(image);
            return id;
        }
        let mut desc = TextureDesc::new(
            self.surface[0],
            self.surface[1],
            gfx::Roles::TARGET | gfx::Roles::COPY_SOURCE,
        );
        desc.format = format;
        let id = self.create_texture(&desc);
        assert!(!id.is_none(), "no Vulkan surface texture");
        id
    }

    fn release_surface(&mut self, id: Texture) {
        let garbage = self.free_texture(id);
        match garbage {
            Garbage::Image(image)
                if [image.width, image.height] == self.surface
                    && self.spare_surfaces.len() < SPARE_SURFACES =>
            {
                self.spare_surfaces.push((self.last_serial, image));
            }
            garbage => self.graveyard.push((self.last_serial, garbage)),
        }
    }

    fn create_sampler(&mut self, desc: &SamplerDesc) -> Sampler {
        let address = |mode| match mode {
            gfx::AddressMode::ClampToEdge => vk::SamplerAddressMode::CLAMP_TO_EDGE,
            gfx::AddressMode::Repeat => vk::SamplerAddressMode::REPEAT,
            gfx::AddressMode::MirrorRepeat => vk::SamplerAddressMode::MIRRORED_REPEAT,
        };
        let filter = |mode| match mode {
            gfx::FilterMode::Nearest => vk::Filter::NEAREST,
            gfx::FilterMode::Linear => vk::Filter::LINEAR,
        };
        if desc.max_anisotropy > 1 {
            self.report(&crate::Error::Invalid("sampler anisotropy"));
            return Sampler::NONE;
        }
        let params = SamplerParams {
            address_u: address(desc.address_u),
            address_v: address(desc.address_v),
            mag: filter(desc.mag),
            min: filter(desc.min),
            mipmap: match desc.mipmap {
                gfx::FilterMode::Nearest => vk::SamplerMipmapMode::NEAREST,
                gfx::FilterMode::Linear => vk::SamplerMipmapMode::LINEAR,
            },
            lod_min: desc.lod_min,
            lod_max: desc.lod_max,
        };
        match resource::create_sampler(&self.device, &params) {
            Ok(handle) => {
                let id = self.objects.samplers.alloc();
                *slot(&mut self.objects.sampler_handles, id.index()) = handle;
                id
            }
            Err(error) => {
                self.report(&error);
                Sampler::NONE
            }
        }
    }

    fn release_sampler(&mut self, id: Sampler) {
        if !id.is_none() {
            self.releases.push(Release::Sampler(id));
        }
    }

    fn create_shader(&mut self, code: ShaderCode<'_>) -> Shader {
        let ShaderCode::SpirV(words) = code else {
            self.report(&crate::Error::Invalid("the Vulkan back end takes SPIR-V"));
            return Shader::NONE;
        };
        if let Some(directory) = &self.dump_spirv {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            words.hash(&mut hasher);
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let path = directory.join(format!("{:016x}.spv", hasher.finish()));
            if let Err(error) = std::fs::write(&path, bytes) {
                eprintln!("Vulkan gfx: cannot write {}: {error}", path.display());
            }
        }
        match ShaderModule::from_words(&self.device, words.to_vec()) {
            Ok(module) => {
                let id = self.objects.shaders.alloc();
                *slot(&mut self.objects.modules, id.index()) = Some(Arc::new(module));
                id
            }
            Err(error) => {
                self.report(&error);
                Shader::NONE
            }
        }
    }

    fn destroy_shader(&mut self, id: Shader) {
        if id.is_none() {
            return;
        }
        assert!(self.objects.shaders.valid(id), "Vulkan gfx: invalid shader");
        if let Some(module) = self.objects.modules[id.index() as usize].take() {
            module.destroy(&self.device);
        }
        self.objects.shaders.release(id);
    }

    fn create_pipeline(&mut self, desc: &PipelineDesc) -> Pipeline {
        let compiled = self.parts(desc).and_then(|parts| parts.compile(desc));
        self.finish_pipeline(compiled)
    }

    fn create_pipeline_async(&mut self, desc: &PipelineDesc, settled: Settled) {
        let id = self.create_pipeline(desc);
        let status = if id.is_none() {
            Status::Failed
        } else {
            Status::Ok
        };
        self.ready.push((
            register(settled),
            Settlement {
                status,
                value: id.word(),
                message: String::new(),
            },
        ));
    }

    fn release_pipeline(&mut self, id: Pipeline) {
        if !id.is_none() {
            self.releases.push(Release::Pipeline(id));
        }
    }

    fn push_error_scope(&mut self, filter: ErrorFilter) {
        self.scopes.push(std::thread::current().id(), filter);
    }

    fn pop_error_scope(&mut self, settled: Settled) {
        let settlement = match self.scopes.pop(std::thread::current().id()) {
            Some(scope) => Settlement {
                status: scope.status,
                value: scope.message.len() as u32,
                message: scope.message,
            },
            None => Settlement {
                status: Status::Failed,
                value: 0,
                message: String::new(),
            },
        };
        self.ready.push((register(settled), settlement));
    }

    fn on_submitted_work_done(&mut self, settled: Settled) {
        self.notices.push((self.last_serial, register(settled)));
    }

    fn release_deferred(&mut self) {
        for release in std::mem::take(&mut self.releases) {
            let garbage = match release {
                Release::Texture(id) => self.free_texture(id),
                Release::Sampler(id) => {
                    let handle = self.objects.sampler(id);
                    self.objects.sampler_handles[id.index() as usize] = vk::Sampler::null();
                    self.objects.samplers.release(id);
                    Garbage::Sampler(handle)
                }
                Release::Pipeline(id) => {
                    assert!(
                        self.objects.pipelines.valid(id),
                        "Vulkan gfx: invalid pipeline"
                    );
                    let pipe = self.objects.pipes[id.index() as usize]
                        .take()
                        .expect("live pipeline");
                    self.objects.pipelines.release(id);
                    Garbage::Pipeline(pipe.pipeline)
                }
            };
            // Every list that may name the object has been submitted.
            self.graveyard.push((self.last_serial, garbage));
        }
    }

    fn create_read_slot(&mut self, size: u32) -> ReadSlot {
        let buffer = Buffer::new(
            &self.device,
            u64::from(size),
            vk::BufferUsageFlags::TRANSFER_DST,
            Class::Read,
        );
        let (buffer, state) = match buffer {
            Ok(buffer) => (Some(buffer), ReadState::Idle),
            Err(error) => {
                self.report(&error);
                (None, ReadState::Failed)
            }
        };
        let id = self.objects.read_ids.alloc();
        *slot(&mut self.objects.reads, id.index()) = ReadSlotState {
            buffer,
            size,
            serial: 0,
            state: Some(state),
            waiter: None,
            taken: false,
            copy: Vec::new(),
        };
        id
    }

    fn destroy_read_slot(&mut self, id: ReadSlot) {
        let read = std::mem::take(self.objects.read(id));
        if let Some(buffer) = read.buffer {
            self.graveyard
                .push((self.last_serial, Garbage::Buffer(buffer)));
        }
        self.objects.read_ids.release(id);
    }

    fn read_size(&self, id: ReadSlot) -> u32 {
        assert!(
            self.objects.read_ids.valid(id),
            "Vulkan gfx: invalid read slot"
        );
        self.objects.reads[id.index() as usize].size
    }

    fn read_state(&self, id: ReadSlot) -> ReadState {
        assert!(
            self.objects.read_ids.valid(id),
            "Vulkan gfx: invalid read slot"
        );
        self.objects.reads[id.index() as usize]
            .state
            .unwrap_or(ReadState::Idle)
    }

    /// Borrows the mapped bytes until the slot is read into again, taken or destroyed.
    fn read_bytes(&self, id: ReadSlot) -> &[u8] {
        assert!(
            self.objects.read_ids.valid(id),
            "Vulkan gfx: invalid read slot"
        );
        let read = &self.objects.reads[id.index() as usize];
        if read.state != Some(ReadState::Ready) || read.taken {
            return &[];
        }
        let buffer = read.buffer.as_ref().expect("ready slot has a buffer");
        if buffer.allocation.cached {
            &buffer.bytes()[..read.size as usize]
        } else {
            &read.copy
        }
    }

    fn take_read(&mut self, id: ReadSlot) -> Vec<u8> {
        let bytes = self.read_bytes(id).to_vec();
        self.objects.read(id).taken = true;
        bytes
    }

    /// Keeps the waiter of a pending slot; hands it back otherwise, to call at once.
    fn on_read(&mut self, id: ReadSlot, waiter: Waiter) -> Option<Waiter> {
        let read = self.objects.read(id);
        if read.state == Some(ReadState::Pending) {
            read.waiter = Some(register(Box::new(move |_| waiter())));
            None
        } else {
            Some(waiter)
        }
    }

    fn submit(&mut self, list: &List) -> Serial {
        assert!(list.backing.is_none(), "gfx list has foreign ring storage");
        let device = Arc::clone(&self.device);
        let alignment = u64::from(self.limit(Limit::UniformAlignment)).max(1);
        let which = self.next_frame;
        self.next_frame = (which + 1) % FLIGHT;
        let frame = &mut self.frames[which];
        frame.begin(&device);
        frame.upload_rings(&device, list, alignment);

        let mut rec = Recorder {
            device: &device,
            objects: &mut self.objects,
            frame,
            list,
            alignment,
            state: Recorded::default(),
        };
        let mut draw = DrawState::default();
        let mut reader = list.reader();
        while let Some(record) = reader.next() {
            match record {
                Record::Texture(t) => {
                    let image = checked(Image::new(
                        &device,
                        &ImageDesc {
                            width: t.desc.width,
                            height: t.desc.height,
                            levels: t.desc.levels,
                            samples: t.desc.samples,
                            format: vk_format(t.desc.format),
                            usage: ImageUsage {
                                target: t.desc.roles.contains(gfx::Roles::TARGET),
                                sampled: t.desc.roles.contains(gfx::Roles::SAMPLED),
                                copy_source: t.desc.roles.contains(gfx::Roles::COPY_SOURCE),
                                copy_dest: t.desc.roles.contains(gfx::Roles::COPY_DEST),
                            },
                        },
                    ));
                    assert!(
                        rec.objects.textures.valid(t.id),
                        "Vulkan gfx: texture record names an unknown id"
                    );
                    if let Some(old) = rec.objects.images[t.id.index() as usize].replace(image) {
                        rec.frame.garbage.push(Garbage::Image(old));
                    }
                    // Written sets may name the id's old views.
                    rec.frame.written.clear();
                }
                Record::Destroy(id) => {
                    assert!(
                        rec.objects.textures.valid(id),
                        "Vulkan gfx: invalid texture"
                    );
                    let image = rec.objects.images[id.index() as usize]
                        .take()
                        .expect("Vulkan gfx: texture has no image");
                    rec.objects.textures.release(id);
                    rec.frame.garbage.push(Garbage::Image(image));
                    rec.frame.written.clear();
                }
                Record::Upload(u) => rec.upload(&u),
                Record::Pass(pass) => {
                    // Layout transitions have to precede dynamic rendering.
                    for op in reader.clone() {
                        match op {
                            Record::EndPass => break,
                            Record::Bind { count, entries } => {
                                rec.samples(&entries[..count as usize])
                            }
                            _ => {}
                        }
                    }
                    rec.begin_pass(&pass);
                    draw = DrawState::default();
                }
                Record::EndPass => device.cmd_end_rendering(rec.cmd()),
                Record::Pipeline(id, _depth) => draw.set(&mut rec, id),
                Record::Bind { count, entries } => {
                    let entries = &entries[..count as usize];
                    if draw.entries != entries {
                        draw.entries = entries.to_vec();
                        draw.bound = None;
                    }
                }
                Record::Uniforms(offset) => draw.offset = offset,
                Record::Geometry(g) => {
                    let vertices = (
                        rec.frame.ring(Ring::Vertex, g.vertex_chunk),
                        g.vertex_offset,
                    );
                    if rec.state.vertices != Some(vertices) {
                        rec.state.vertices = Some(vertices);
                        // SAFETY: the ring chunks hold the batch's bytes for this submission.
                        unsafe {
                            device.raw().cmd_bind_vertex_buffers(
                                rec.cmd(),
                                0,
                                &[vertices.0],
                                &[u64::from(vertices.1)],
                            )
                        };
                    }
                    if g.index_chunk != 0 {
                        let indices = (
                            rec.frame.ring(Ring::Index, g.index_chunk - 1),
                            g.index_offset,
                        );
                        if rec.state.indices != Some(indices) {
                            rec.state.indices = Some(indices);
                            // SAFETY: as above.
                            unsafe {
                                device.raw().cmd_bind_index_buffer(
                                    rec.cmd(),
                                    indices.0,
                                    u64::from(indices.1),
                                    vk::IndexType::UINT32,
                                );
                            }
                        }
                    }
                }
                Record::Scissor(s) => {
                    draw.scissor_empty = s.width == 0 || s.height == 0;
                    if !draw.scissor_empty {
                        rec.scissor(s);
                    }
                }
                Record::Viewport(v) => {
                    draw.viewport_empty = v[2] == 0.0 || v[3] == 0.0;
                    if !draw.viewport_empty {
                        rec.viewport(v);
                    }
                }
                Record::Draw(d) => draw.draw(&mut rec, d.first, d.count, d.indexed),
                Record::DrawSplit(d) => {
                    for triangle in 0..d.count / 3 {
                        for &pipeline in &d.pipelines[..d.passes as usize] {
                            draw.set(&mut rec, pipeline);
                            draw.draw(&mut rec, d.first + triangle * 3, 3, d.indexed);
                        }
                    }
                }
                Record::CopyTexture {
                    source,
                    source_mip,
                    dest,
                    dest_mip,
                    width,
                    height,
                } => {
                    rec.copy_area(source, source_mip, dest, dest_mip, width, height);
                }
                Record::Read(r) => rec.read(&r),
                Record::Fill(f) => {
                    if draw.viewport_empty || f.rect.width == 0 || f.rect.height == 0 {
                        continue;
                    }
                    rec.scissor(f.rect);
                    rec.utility(f.pipeline, &[Entry::params(0)], &f.params);
                    draw.pipeline = None;
                    draw.bound = None;
                    draw.scissor_empty = false;
                }
                Record::Blit(b) => rec.blit(
                    b.target,
                    b.target_mip,
                    b.pipeline,
                    &b.entries[..b.entry_count as usize],
                    &b.params[..b.params_count as usize],
                    b.viewport,
                ),
                Record::Copy(c) => rec.blit(
                    c.dest,
                    0,
                    c.pipeline,
                    &[
                        Entry::texture(0, c.colour, 0, 0),
                        Entry::texture(1, c.depth, 0, 0),
                        Entry::params(2),
                    ],
                    &c.params,
                    None,
                ),
                Record::Present(p) => {
                    let (entries, used) = p.bindings();
                    rec.blit(
                        p.target,
                        0,
                        p.pipeline,
                        &entries[..used],
                        p.params.as_slice().as_flattened(),
                        Some(p.viewport),
                    );
                    if let Some(overlay) = list.overlay {
                        let ui = [
                            Entry::texture(0, overlay.texture, 0, 0),
                            Entry::sampler(1, p.sampler),
                        ];
                        rec.samples(&ui);
                        rec.begin_pass(&PassDesc::load(p.target, Texture::NONE));
                        rec.utility(overlay.pipeline, &ui, &[]);
                        device.cmd_end_rendering(rec.cmd());
                    }
                }
            }
        }

        let Recorder { frame, objects, .. } = rec;
        if frame.params_at != 0 {
            checked(
                frame
                    .params
                    .as_ref()
                    .expect("parameters were written")
                    .flush(&device, 0, frame.params_at),
            );
        }
        // SAFETY: recording is complete.
        checked(device.check(unsafe { device.raw().end_command_buffer(frame.cmd) }));
        frame.serial = checked(device.submit(&[frame.cmd], &[], &[]));
        self.last_serial = frame.serial;
        for garbage in frame.garbage.drain(..) {
            self.graveyard.push((frame.serial, garbage));
        }
        for &id in &frame.read_ids {
            let read = objects.read(id);
            read.serial = self.last_serial;
            read.state = Some(ReadState::Pending);
            read.taken = false;
        }
        let done = self.completed();
        self.bury(done);
        self.last_serial
    }

    fn completed(&mut self) -> Serial {
        checked(self.device.completed())
    }
}

impl Backend for Vulkan {
    const KIND: Kind = Kind {
        language: Language::Spirv,
        blocking_wait: true,
        mapped_rings: false,
        background_compile: false,
        presenter_thread: false,
    };

    fn caps(&self) -> Caps {
        self.lock().caps()
    }

    fn limit(&self, which: Limit) -> u32 {
        self.lock().limit(which)
    }

    fn create_texture(&self, desc: &TextureDesc) -> Texture {
        self.lock().create_texture(desc)
    }

    fn release_texture(&self, id: Texture, destroy: bool) {
        self.lock().release_texture(id, destroy);
    }

    fn surface_format(&self) -> Option<Format> {
        self.lock().surface_format()
    }

    fn acquire_surface(&self) -> Texture {
        self.lock().acquire_surface()
    }

    fn release_surface(&self, id: Texture) {
        self.lock().release_surface(id);
    }

    fn create_sampler(&self, desc: &SamplerDesc) -> Sampler {
        self.lock().create_sampler(desc)
    }

    fn release_sampler(&self, id: Sampler) {
        self.lock().release_sampler(id);
    }

    fn create_shader(&self, code: ShaderCode<'_>) -> Shader {
        self.lock().create_shader(code)
    }

    fn destroy_shader(&self, id: Shader) {
        self.lock().destroy_shader(id);
    }

    fn create_pipeline(&self, desc: &PipelineDesc) -> Pipeline {
        // Compiled outside the lock, so another thread's draws go on meanwhile.
        let parts = self.lock().parts(desc);
        let compiled = parts.and_then(|parts| parts.compile(desc));
        self.lock().finish_pipeline(compiled)
    }

    fn create_pipeline_async(&self, desc: &PipelineDesc, settled: Settled) {
        self.lock().create_pipeline_async(desc, settled);
    }

    fn release_pipeline(&self, id: Pipeline) {
        self.lock().release_pipeline(id);
    }

    fn push_error_scope(&self, filter: ErrorFilter) {
        self.lock().push_error_scope(filter);
    }

    fn pop_error_scope(&self, settled: Settled) {
        self.lock().pop_error_scope(settled);
    }

    fn on_submitted_work_done(&self, settled: Settled) {
        self.lock().on_submitted_work_done(settled);
    }

    fn release_deferred(&self) {
        self.lock().release_deferred();
    }

    fn create_read_slot(&self, size: u32) -> ReadSlot {
        self.lock().create_read_slot(size)
    }

    fn destroy_read_slot(&self, id: ReadSlot) {
        self.lock().destroy_read_slot(id);
    }

    fn read_size(&self, id: ReadSlot) -> u32 {
        self.lock().read_size(id)
    }

    fn read_state(&self, id: ReadSlot) -> ReadState {
        self.lock().read_state(id)
    }

    fn read_with<R>(&self, id: ReadSlot, f: impl FnOnce(&[u8]) -> R) -> R {
        f(self.lock().read_bytes(id))
    }

    fn take_read(&self, id: ReadSlot) -> Vec<u8> {
        self.lock().take_read(id)
    }

    fn on_read(&self, id: ReadSlot, waiter: Waiter) {
        let ready = self.lock().on_read(id, waiter);
        if let Some(waiter) = ready {
            waiter();
        }
    }

    fn submit(&self, list: &List) -> Serial {
        self.lock().submit(list)
    }

    fn completed(&self) -> Serial {
        self.lock().completed()
    }

    fn poll(&self, block: bool) {
        if block {
            // Waits outside the lock so other threads keep recording and presenting.
            let (device, serial) = {
                let inner = self.lock();
                (Arc::clone(&inner.device), inner.last_serial)
            };
            checked(device.wait(serial));
        }
        self.drain();
    }

    fn wait(&self, serial: Serial) {
        checked(self.device().wait(serial));
        self.drain();
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.device.wait_idle();
        let device = Arc::clone(&self.device);
        for frame in &mut self.frames {
            frame.shutdown(&device);
        }
        self.release_deferred();
        for (_, image) in self.spare_surfaces.drain(..) {
            image.destroy(&device);
        }
        for (_, garbage) in self.graveyard.drain(..) {
            garbage.destroy(&device);
        }
        let objects = std::mem::take(&mut self.objects);
        for image in objects.images.into_iter().flatten() {
            image.destroy(&device);
        }
        for sampler in objects.sampler_handles {
            if sampler != vk::Sampler::null() {
                // SAFETY: the device is idle.
                unsafe { device.raw().destroy_sampler(sampler, None) };
            }
        }
        for module in objects.modules.into_iter().flatten() {
            module.destroy(&device);
        }
        for pipe in objects.pipes.into_iter().flatten() {
            pipe.pipeline.destroy(&device);
        }
        for read in objects.reads {
            if let Some(buffer) = read.buffer {
                buffer.destroy(&device);
            }
        }
        for (_, layout) in self.layouts.drain() {
            if let Ok(layout) = Arc::try_unwrap(layout) {
                layout.destroy(&device);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_scope_catches_the_errors_of_its_own_thread() {
        let own = std::thread::current().id();
        let other = std::thread::spawn(|| std::thread::current().id())
            .join()
            .expect("thread");
        let mut scopes = Scopes::default();
        scopes.push(own, ErrorFilter::OutOfMemory);
        // The other thread's failure stays uncaught, which ends the run.
        assert!(!scopes.catch(other, Status::OutOfMemory, "theirs"));
        assert!(!scopes.catch(own, Status::Validation, "another kind"));
        scopes.push(other, ErrorFilter::OutOfMemory);
        assert!(scopes.catch(own, Status::OutOfMemory, "first"));
        assert!(scopes.catch(own, Status::OutOfMemory, "second"));
        let scope = scopes.pop(own).expect("this thread's scope");
        assert_eq!(scope.status, Status::OutOfMemory);
        assert_eq!(scope.message, "first");
        assert!(scopes.pop(own).is_none());
        assert_eq!(scopes.pop(other).expect("their scope").status, Status::Ok);
    }

    fn area(width: u32, height: u32) -> Rect {
        Rect::sized(width, height)
    }

    #[test]
    fn bars_surround_the_covered_pixels() {
        let whole = area(1920, 1080);
        assert!(bars(whole, [0.0, 0.0, 1920.0, 1080.0]).is_empty());
        assert_eq!(
            bars(whole, [240.0, 0.0, 1440.0, 1080.0]),
            vec![
                Rect {
                    x: 0,
                    y: 0,
                    width: 240,
                    height: 1080
                },
                Rect {
                    x: 1680,
                    y: 0,
                    width: 240,
                    height: 1080
                },
            ]
        );
        // Partly covered edge pixels are cleared too; the draw then writes those it covers.
        assert_eq!(
            bars(area(10, 10), [1.5, 2.25, 7.0, 5.5]),
            vec![
                Rect {
                    x: 0,
                    y: 0,
                    width: 10,
                    height: 3
                },
                Rect {
                    x: 0,
                    y: 7,
                    width: 10,
                    height: 3
                },
                Rect {
                    x: 0,
                    y: 3,
                    width: 2,
                    height: 4
                },
                Rect {
                    x: 8,
                    y: 3,
                    width: 2,
                    height: 4
                },
            ]
        );
        assert_eq!(bars(area(4, 4), [1.2, 0.0, 0.5, 4.0]), vec![area(4, 4)]);
        assert!(bars(area(4, 4), [-2.0, -2.0, 8.0, 8.0]).is_empty());
    }
}
