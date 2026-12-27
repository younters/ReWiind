//! Direct encoding of render and transfer work into one command buffer
//! (`zig/gfx/metal/encoder.zig`). Redundant pipeline, depth, texture, sampler and uniform
//! buffer calls are skipped.

use std::ffi::c_void;
use std::ptr::{self, NonNull};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSRange;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLClearColor, MTLCommandBuffer as _, MTLCommandEncoder as _,
    MTLIndexType, MTLLoadAction, MTLOrigin, MTLPrimitiveType, MTLRenderCommandEncoder,
    MTLRenderPassDescriptor, MTLScissorRect, MTLSize, MTLStoreAction, MTLViewport,
};

use crate::device::fits;
use crate::pipeline::{MtlDepthState, MtlPipeline, vertex_index};
use crate::queue::CommandBuffer;
use crate::rings::MtlBuffer;
use crate::texture::{MtlSampler, MtlTexture, Rect};

pub type RenderEncoder = ProtocolObject<dyn MTLRenderCommandEncoder>;
pub type BlitEncoder = ProtocolObject<dyn MTLBlitCommandEncoder>;

/// Texture argument slots: GX 0–7, replacements 8–15, the utility texture 16.
pub const TEXTURE_SLOTS: usize = 17;
/// Sampler argument slots: GX 0–7, utility 8–15.
pub const SAMPLER_SLOTS: usize = 16;

/// How an attachment starts. `Discard` clears, as the Zig executor does: the reference
/// profile trusts no undefined contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Load,
    Clear,
    Discard,
}

pub struct ColourAttachment<'a> {
    pub texture: &'a MtlTexture,
    pub level: u32,
    pub start: Start,
    pub clear: [f64; 4],
}

pub struct DepthAttachment<'a> {
    pub texture: &'a MtlTexture,
    pub level: u32,
    pub start: Start,
    pub clear: f32,
}

pub struct Encoder {
    pub command: Retained<CommandBuffer>,
    render: Option<Retained<RenderEncoder>>,
    transfer: Option<Retained<BlitEncoder>>,
    width: u32,
    height: u32,
    empty_scissor: bool,
    pipeline: *const MtlPipeline,
    depth_state: *const MtlDepthState,
    index: Option<Retained<MtlBuffer>>,
    index_offset: usize,
    index_count: u32,
    textures: [*const MtlTexture; TEXTURE_SLOTS],
    samplers: [*const MtlSampler; SAMPLER_SLOTS],
    uniform: *const MtlBuffer,
}

impl Encoder {
    pub fn new(command: Retained<CommandBuffer>) -> Encoder {
        Encoder {
            command,
            render: None,
            transfer: None,
            width: 0,
            height: 0,
            empty_scissor: false,
            pipeline: ptr::null(),
            depth_state: ptr::null(),
            index: None,
            index_offset: 0,
            index_count: 0,
            textures: [ptr::null(); TEXTURE_SLOTS],
            samplers: [ptr::null(); SAMPLER_SLOTS],
            uniform: ptr::null(),
        }
    }

    pub fn in_pass(&self) -> bool {
        self.render.is_some()
    }

    /// The blit encoder, started on first use outside a render pass.
    pub fn blit(&mut self) -> &BlitEncoder {
        assert!(self.render.is_none(), "Metal transfer inside render pass");
        self.transfer.get_or_insert_with(|| {
            self.command
                .blitCommandEncoder()
                .expect("Metal could not create a blit encoder")
        })
    }

    pub fn finish_blit(&mut self) {
        if let Some(transfer) = self.transfer.take() {
            transfer.endEncoding();
        }
    }

    /// Starts a render pass of `size` (the attached mip's extent). Every attachment is
    /// stored at the end.
    pub fn begin(
        &mut self,
        colour: Option<ColourAttachment<'_>>,
        depth: Option<DepthAttachment<'_>>,
        size: (u32, u32),
    ) -> bool {
        let whole = Rect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        self.begin_area(colour, depth, size, whole)
    }

    /// As [`Self::begin`]. An `area` that is not empty limits what is loaded and stored to
    /// the tiles from the origin to its far corner: Metal's render target size has no offset.
    pub fn begin_area(
        &mut self,
        colour: Option<ColourAttachment<'_>>,
        depth: Option<DepthAttachment<'_>>,
        size: (u32, u32),
        area: Rect,
    ) -> bool {
        assert!(self.render.is_none(), "Metal render pass is already open");
        assert!(
            colour.is_some() || depth.is_some(),
            "Metal render pass has no attachments"
        );
        self.finish_blit();
        let desc = MTLRenderPassDescriptor::renderPassDescriptor();
        if let Some(c) = colour {
            // SAFETY: index 0 always exists in the colour attachment array.
            let attachment = unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) };
            attachment.setTexture(Some(c.texture));
            attachment.setLevel(c.level as usize);
            attachment.setLoadAction(load_action(c.start));
            attachment.setStoreAction(MTLStoreAction::Store);
            if c.start != Start::Load {
                let [r, g, b, a] = c.clear;
                attachment.setClearColor(MTLClearColor {
                    red: r,
                    green: g,
                    blue: b,
                    alpha: a,
                });
            }
        }
        if let Some(d) = depth {
            let attachment = desc.depthAttachment();
            attachment.setTexture(Some(d.texture));
            attachment.setLevel(d.level as usize);
            attachment.setLoadAction(load_action(d.start));
            attachment.setStoreAction(MTLStoreAction::Store);
            if d.start != Start::Load {
                attachment.setClearDepth(f64::from(d.clear));
            }
        }
        let limited = area.width != 0 && area.height != 0;
        if limited {
            desc.setRenderTargetWidth((area.x + area.width).min(size.0) as usize);
            desc.setRenderTargetHeight((area.y + area.height).min(size.1) as usize);
        }
        let Some(render) = self.command.renderCommandEncoderWithDescriptor(&desc) else {
            return false;
        };
        self.render = Some(render);
        (self.width, self.height) = size;
        self.pipeline = ptr::null();
        self.depth_state = ptr::null();
        self.index = None;
        self.textures = [ptr::null(); TEXTURE_SLOTS];
        self.samplers = [ptr::null(); SAMPLER_SLOTS];
        self.uniform = ptr::null();
        self.empty_scissor = false;
        if limited {
            // The default viewport is the limited size.
            self.viewport([0.0, 0.0, size.0 as f32, size.1 as f32, 0.0, 1.0]);
        }
        true
    }

    pub fn end(&mut self) {
        self.render
            .take()
            .expect("Metal draw operation outside a render pass")
            .endEncoding();
    }

    fn active(&self) -> &RenderEncoder {
        self.render
            .as_deref()
            .expect("Metal draw operation outside a render pass")
    }

    pub fn set_pipeline(&mut self, pipeline: &MtlPipeline, depth: Option<&MtlDepthState>) {
        let pipeline_ptr: *const MtlPipeline = pipeline;
        if self.pipeline != pipeline_ptr {
            self.active().setRenderPipelineState(pipeline);
            self.pipeline = pipeline_ptr;
        }
        let depth_ptr = depth.map_or(ptr::null(), |d| d as *const MtlDepthState);
        if self.depth_state != depth_ptr {
            self.active().setDepthStencilState(depth);
            self.depth_state = depth_ptr;
        }
    }

    /// Forgets the pipeline, so the next `set_pipeline` sets it again.
    pub fn forget_pipeline(&mut self) {
        self.pipeline = ptr::null();
    }

    pub fn scissor(&mut self, rect: Rect) {
        assert!(
            fits(
                u64::from(self.width),
                u64::from(rect.x),
                u64::from(rect.width)
            ) && fits(
                u64::from(self.height),
                u64::from(rect.y),
                u64::from(rect.height)
            ),
            "Metal scissor outside render target"
        );
        self.empty_scissor = rect.width == 0 || rect.height == 0;
        if !self.empty_scissor {
            self.active().setScissorRect(MTLScissorRect {
                x: rect.x as usize,
                y: rect.y as usize,
                width: rect.width as usize,
                height: rect.height as usize,
            });
        }
    }

    /// x, y, width, height, near, far.
    pub fn viewport(&mut self, v: [f32; 6]) {
        let [x, y, width, height, near, far] = v.map(f64::from);
        self.active().setViewport(MTLViewport {
            originX: x,
            originY: y,
            width,
            height,
            znear: near,
            zfar: far,
        });
    }

    pub fn vertex(&mut self, buffer: &MtlBuffer, offset: u32) {
        // SAFETY: the buffer outlives the submission (rings retire it by serial) and the
        // offset is inside it (`Rings::get`).
        unsafe {
            self.active().setVertexBuffer_offset_atIndex(
                Some(buffer),
                offset as usize,
                vertex_index(0),
            )
        };
    }

    /// Sets the index buffer for later indexed draws: `count` `u32` indices from `offset`.
    pub fn indices(&mut self, buffer: Option<(Retained<MtlBuffer>, u32, u32)>) {
        match buffer {
            Some((buffer, offset, count)) => {
                self.index = Some(buffer);
                self.index_offset = offset as usize;
                self.index_count = count;
            }
            None => self.index = None,
        }
    }

    pub fn draw(&mut self, first: u32, count: u32, indexed: bool) {
        assert!(!self.pipeline.is_null(), "Metal draw has no pipeline");
        if count == 0 || self.empty_scissor {
            return;
        }
        let render = self.active();
        if indexed {
            let index = self.index.as_deref().filter(|_| {
                fits(
                    u64::from(self.index_count),
                    u64::from(first),
                    u64::from(count),
                )
            });
            let index = index.expect("Metal draw outside index buffer");
            // SAFETY: the range was checked against the index count, and the index buffer
            // outlives the submission.
            unsafe {
                render.drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset(
                    MTLPrimitiveType::Triangle,
                    count as usize,
                    MTLIndexType::UInt32,
                    index,
                    self.index_offset + first as usize * 4,
                )
            };
        } else {
            // SAFETY: a non-indexed draw; vertex fetches are bounded by the bound buffer.
            unsafe {
                render.drawPrimitives_vertexStart_vertexCount(
                    MTLPrimitiveType::Triangle,
                    first as usize,
                    count as usize,
                )
            };
        }
    }

    /// Binds fragment textures and samplers, setting only the changed range of each.
    pub fn bindings(
        &mut self,
        textures: &[*const MtlTexture; TEXTURE_SLOTS],
        samplers: &[*const MtlSampler; SAMPLER_SLOTS],
    ) {
        let render = self
            .render
            .as_deref()
            .expect("Metal draw operation outside a render pass");
        if let Some(range) = changed(&mut self.textures, textures) {
            // SAFETY: the range lies inside the array, whose entries are live textures or null.
            unsafe {
                render.setFragmentTextures_withRange(ptr_at(&self.textures, range.location), range)
            };
        }
        if let Some(range) = changed(&mut self.samplers, samplers) {
            // SAFETY: as above, for samplers.
            unsafe {
                render.setFragmentSamplerStates_withRange(
                    ptr_at(&self.samplers, range.location),
                    range,
                )
            };
        }
    }

    /// The uniform buffer at vertex and fragment index 0, from `offset`.
    pub fn uniform(&mut self, buffer: &MtlBuffer, offset: u32) {
        let buffer_ptr: *const MtlBuffer = buffer;
        let render = self.active();
        if self.uniform == buffer_ptr {
            // SAFETY: the bound buffer is unchanged and the offset lies inside it.
            unsafe {
                render.setVertexBufferOffset_atIndex(offset as usize, 0);
                render.setFragmentBufferOffset_atIndex(offset as usize, 0);
            }
        } else {
            // SAFETY: the buffer outlives the submission and the offset lies inside it.
            unsafe {
                render.setVertexBuffer_offset_atIndex(Some(buffer), offset as usize, 0);
                render.setFragmentBuffer_offset_atIndex(Some(buffer), offset as usize, 0);
            }
            self.uniform = buffer_ptr;
        }
    }

    /// Parameter words at fragment buffer `index`, copied into the command stream.
    pub fn params(&mut self, index: usize, words: &[u32]) {
        assert!(!words.is_empty(), "Metal parameter binding is empty");
        let render = self.active();
        // SAFETY: Metal copies `words` before returning.
        unsafe {
            render.setFragmentBytes_length_atIndex(
                NonNull::from(words).cast::<c_void>(),
                std::mem::size_of_val(words),
                index,
            )
        };
        if index == 0 {
            self.uniform = ptr::null();
        }
    }
}

fn load_action(start: Start) -> MTLLoadAction {
    match start {
        Start::Load => MTLLoadAction::Load,
        Start::Clear | Start::Discard => MTLLoadAction::Clear,
    }
}

/// Copies `desired` into `previous` and returns the range that changed.
fn changed<T>(previous: &mut [*const T], desired: &[*const T]) -> Option<NSRange> {
    let mut first = previous.len();
    let mut end = 0;
    for (index, (old, &new)) in previous.iter_mut().zip(desired).enumerate() {
        if *old == new {
            continue;
        }
        *old = new;
        first = first.min(index);
        end = index + 1;
    }
    (first < end).then(|| NSRange::new(first, end - first))
}

fn ptr_at<T>(array: &[*const T], index: usize) -> NonNull<*const T> {
    NonNull::from(&array[index])
}

pub fn origin(rect: Rect) -> MTLOrigin {
    MTLOrigin {
        x: rect.x as usize,
        y: rect.y as usize,
        z: 0,
    }
}

pub fn size(rect: Rect) -> MTLSize {
    MTLSize {
        width: rect.width as usize,
        height: rect.height as usize,
        depth: 1,
    }
}

/// Copies a texture region into a buffer, rows `pitch` bytes apart from `offset`.
pub fn read(
    e: &mut Encoder,
    source: &MtlTexture,
    level: u32,
    rect: Rect,
    buffer: &MtlBuffer,
    offset: u32,
    pitch: u32,
) {
    // SAFETY: the caller checked the region against the texture and the byte range against
    // the buffer; both outlive the submission.
    unsafe {
        e.blit().copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
            source,
            0,
            level as usize,
            origin(rect),
            size(rect),
            buffer,
            offset as usize,
            pitch as usize,
            0,
        )
    };
}

/// Copies buffer rows `pitch` bytes apart from `offset` into a texture region.
pub fn upload(
    e: &mut Encoder,
    buffer: &MtlBuffer,
    offset: u32,
    pitch: u32,
    target: &MtlTexture,
    level: u32,
    rect: Rect,
) {
    // SAFETY: as for `read`, in the other direction.
    unsafe {
        e.blit().copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
            buffer,
            offset as usize,
            pitch as usize,
            0,
            size(rect),
            target,
            0,
            level as usize,
            origin(rect),
        )
    };
}

/// Copies a region at the origin of one mip into another texture's mip.
pub fn copy_texture(
    e: &mut Encoder,
    source: &MtlTexture,
    source_level: u32,
    dest: &MtlTexture,
    dest_level: u32,
    rect: Rect,
) {
    // SAFETY: the caller checked the region against both textures, which have one sample.
    unsafe {
        e.blit().copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
            source,
            0,
            source_level as usize,
            MTLOrigin { x: 0, y: 0, z: 0 },
            size(rect),
            dest,
            0,
            dest_level as usize,
            MTLOrigin { x: 0, y: 0, z: 0 },
        )
    };
}

/// Clears every mip of a new texture to zero (colour) or 0.0 (depth): new textures read as
/// zero in the reference profile.
pub fn clear(
    e: &mut Encoder,
    texture: &MtlTexture,
    levels: u32,
    depth: bool,
    extent: impl Fn(u32) -> (u32, u32),
) {
    for level in (0..32).filter(|level| levels & (1 << level) != 0) {
        let started = if depth {
            e.begin(
                None,
                Some(DepthAttachment {
                    texture,
                    level,
                    start: Start::Clear,
                    clear: 0.0,
                }),
                extent(level),
            )
        } else {
            e.begin(
                Some(ColourAttachment {
                    texture,
                    level,
                    start: Start::Clear,
                    clear: [0.0; 4],
                }),
                None,
                extent(level),
            )
        };
        assert!(started, "Metal could not start texture clear");
        e.end();
    }
}
