//! Render pipelines (`zig/metal/pipeline.zig` `prepareNative`, `setupColor`, `setupVertex`,
//! the asynchronous compile, and `zig/gfx/metal/backend.zig` `drawPipeline`).
//!
//! Shaders bind fixed slots (`docs/zig-metal.md`, "Shader bindings"), so no reflection or
//! automatic layout is made. Descriptions use Metal's own enumerations; the `webgpu_*`
//! helpers convert the WebGPU-ordered values the renderer's descriptions carry.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSError;
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLColorWriteMask, MTLCompareFunction,
    MTLDepthStencilDescriptor, MTLDepthStencilState, MTLDevice as _, MTLPixelFormat,
    MTLPrimitiveTopologyClass, MTLRenderPipelineDescriptor, MTLRenderPipelineState,
    MTLVertexDescriptor, MTLVertexFormat, MTLVertexStepFunction,
};

use crate::Shared;
use crate::archive::Archive;
use crate::device::{Device, Error, Format};
use crate::library::{self, Library};

pub type MtlPipeline = ProtocolObject<dyn MTLRenderPipelineState>;
pub type MtlDepthState = ProtocolObject<dyn MTLDepthStencilState>;

/// Vertex buffer slots 0–7 use Metal buffer indices 30–23.
pub fn vertex_index(slot: usize) -> usize {
    30 - slot
}

/// Metal argument indices of the shared binding convention, from WebGPU group 0 bindings.
pub mod slots {
    /// Uniform and parameter buffers keep their binding number below the vertex buffers.
    pub fn buffer(binding: u32) -> Option<usize> {
        (binding < 23).then_some(binding as usize)
    }

    /// GX textures 1–8, replacement textures 17–24, the utility texture 0.
    pub fn texture(binding: u32) -> Option<usize> {
        match binding {
            0 => Some(16),
            1..=8 => Some(binding as usize - 1),
            17..=24 => Some(binding as usize - 9),
            _ => None,
        }
    }

    /// GX samplers 9–16, minification samplers 25–32, utility samplers 0–7.
    pub fn sampler(binding: u32) -> Option<usize> {
        match binding {
            0..=7 => Some(binding as usize + 8),
            9..=16 => Some(binding as usize - 9),
            25..=32 => Some(binding as usize - 17),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlendComponent {
    pub src: MTLBlendFactor,
    pub dst: MTLBlendFactor,
    pub op: MTLBlendOperation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Blend {
    pub color: BlendComponent,
    pub alpha: BlendComponent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DepthState {
    pub compare: MTLCompareFunction,
    pub write: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VertexAttribute {
    pub format: MTLVertexFormat,
    pub offset: u32,
    pub location: u32,
}

/// One vertex buffer in slot 0, stepped per vertex (a stride of zero fetches element zero
/// for every vertex).
#[derive(Clone, Copy, Debug)]
pub struct VertexLayout<'a> {
    pub stride: u32,
    pub attributes: &'a [VertexAttribute],
}

/// A triangle-list pipeline with one colour target.
#[derive(Clone, Copy, Debug)]
pub struct PipelineSpec<'a> {
    pub library: &'a Library,
    pub vertex_entry: &'a str,
    pub fragment_entry: &'a str,
    /// Fragment function constants, by name.
    pub constants: &'a [(&'a str, f64)],
    pub format: Format,
    pub write_mask: MTLColorWriteMask,
    pub samples: u32,
    /// `None` for pipelines used in passes without a depth attachment. The state given
    /// here is baked into the pipeline; draws may replace it (`DepthStates`).
    pub depth: Option<DepthState>,
    pub blend: Option<Blend>,
    /// `None` for the full-target triangle of the utility pipelines.
    pub vertex: Option<VertexLayout<'a>>,
}

/// A compiled pipeline and its baked depth state.
#[derive(Clone)]
pub struct Pipeline {
    pub state: Retained<MtlPipeline>,
    pub depth: Option<Retained<MtlDepthState>>,
}

/// A descriptor ready to compile, with its baked depth state.
pub struct Prepared {
    pub descriptor: Retained<MTLRenderPipelineDescriptor>,
    pub depth: Option<Retained<MtlDepthState>>,
}

fn invalid(what: &str) -> Error {
    Error::Validation(format!("invalid Metal pipeline: {what}"))
}

/// Builds the descriptor (`prepareNative`). The archive, when there is one, is attached as a
/// search archive.
pub fn prepare(
    device: &Device,
    spec: &PipelineSpec<'_>,
    archive: Option<&Archive>,
) -> Result<Prepared, Error> {
    if !matches!(spec.samples, 1 | 2 | 4 | 8) || !device.supports_sample_count(spec.samples) {
        return Err(invalid("sample count"));
    }
    if spec.format.is_depth() {
        return Err(invalid("depth colour target"));
    }
    let descriptor = MTLRenderPipelineDescriptor::new();
    let vertex = library::function(spec.library, spec.vertex_entry, &[])?;
    descriptor.setVertexFunction(Some(&vertex));
    let fragment = library::function(spec.library, spec.fragment_entry, spec.constants)?;
    descriptor.setFragmentFunction(Some(&fragment));
    if let Some(layout) = spec.vertex {
        let layout = vertex_descriptor(layout)?;
        descriptor.setVertexDescriptor(Some(&layout));
    }

    // SAFETY: index 0 always exists in the colour attachment array.
    let attachment = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
    attachment.setPixelFormat(spec.format.pixel_format());
    attachment.setWriteMask(spec.write_mask);
    if let Some(blend) = spec.blend {
        for component in [blend.color, blend.alpha] {
            let min_max =
                component.op == MTLBlendOperation::Min || component.op == MTLBlendOperation::Max;
            if min_max
                && (component.src != MTLBlendFactor::One || component.dst != MTLBlendFactor::One)
            {
                return Err(invalid("min and max blending take factors one and one"));
            }
        }
        attachment.setBlendingEnabled(true);
        attachment.setRgbBlendOperation(blend.color.op);
        attachment.setAlphaBlendOperation(blend.alpha.op);
        attachment.setSourceRGBBlendFactor(blend.color.src);
        attachment.setDestinationRGBBlendFactor(blend.color.dst);
        attachment.setSourceAlphaBlendFactor(blend.alpha.src);
        attachment.setDestinationAlphaBlendFactor(blend.alpha.dst);
    }
    descriptor.setRasterSampleCount(spec.samples as usize);
    // SAFETY: triangle lists only.
    unsafe { descriptor.setInputPrimitiveTopology(MTLPrimitiveTopologyClass::Triangle) };

    let depth = match spec.depth {
        Some(state) => {
            descriptor.setDepthAttachmentPixelFormat(MTLPixelFormat::Depth32Float);
            Some(depth_state(device, state)?)
        }
        None => None,
    };
    if let Some(archive) = archive {
        archive.use_for(&descriptor);
    }
    Ok(Prepared { descriptor, depth })
}

fn vertex_descriptor(layout: VertexLayout<'_>) -> Result<Retained<MTLVertexDescriptor>, Error> {
    // SAFETY: a plain allocation.
    let vertex = unsafe { MTLVertexDescriptor::new() };
    if layout.stride > 2048 || !layout.stride.is_multiple_of(4) || layout.attributes.len() > 11 {
        return Err(invalid("vertex layout"));
    }
    if layout.attributes.is_empty() {
        return Ok(vertex);
    }
    let index = vertex_index(0);
    let mut locations = 0u16;
    let mut extent = 0u32;
    for attribute in layout.attributes {
        let width = match attribute.format {
            MTLVertexFormat::Float4 => 16,
            MTLVertexFormat::Float3 => 12,
            MTLVertexFormat::Float2 => 8,
            MTLVertexFormat::UChar4Normalized => 4,
            _ => return Err(invalid("vertex format")),
        };
        let max_extent = if layout.stride == 0 {
            2048
        } else {
            layout.stride
        };
        let bit = 1u16.checked_shl(attribute.location).unwrap_or(0);
        if attribute.location >= 11
            || attribute.offset % 4 != 0
            || !crate::device::fits(u64::from(max_extent), u64::from(attribute.offset), width)
            || locations & bit != 0
        {
            return Err(invalid("vertex attribute"));
        }
        locations |= bit;
        extent = extent.max(attribute.offset + width as u32);
        // SAFETY: locations below 11 exist in the attribute array.
        let entry = unsafe {
            vertex
                .attributes()
                .objectAtIndexedSubscript(attribute.location as usize)
        };
        entry.setFormat(attribute.format);
        // SAFETY: offsets and buffer indices were range-checked above.
        unsafe {
            entry.setOffset(attribute.offset as usize);
            entry.setBufferIndex(index);
        }
    }
    // SAFETY: buffer index 30 exists in the layout array.
    let buffer = unsafe { vertex.layouts().objectAtIndexedSubscript(index) };
    let constant = layout.stride == 0;
    // SAFETY: valid step functions, rates and strides. Metal requires a nonzero stride even
    // for the constant step function, which always fetches element zero.
    unsafe {
        buffer.setStepFunction(if constant {
            MTLVertexStepFunction::Constant
        } else {
            MTLVertexStepFunction::PerVertex
        });
        buffer.setStepRate(usize::from(!constant));
        buffer.setStride(if constant { extent } else { layout.stride } as usize);
    }
    Ok(vertex)
}

fn depth_state(device: &Device, state: DepthState) -> Result<Retained<MtlDepthState>, Error> {
    // SAFETY: a plain allocation.
    let desc = unsafe { MTLDepthStencilDescriptor::new() };
    desc.setDepthCompareFunction(state.compare);
    desc.setDepthWriteEnabled(state.write);
    device
        .device
        .newDepthStencilStateWithDescriptor(&desc)
        .ok_or_else(|| Error::OutOfMemory("Metal depth state creation failed".into()))
}

/// Compiles on this thread, recording the functions in the archive when there is one.
pub fn compile(
    device: &Device,
    prepared: Prepared,
    archive: Option<&mut Archive>,
) -> Result<Pipeline, Error> {
    let state = device
        .device
        .newRenderPipelineStateWithDescriptor_error(&prepared.descriptor)
        .map_err(|error| {
            Error::Validation(format!(
                "Metal pipeline compilation failed: {}",
                error.localizedDescription()
            ))
        })?;
    if let Some(archive) = archive {
        archive.record(device, &prepared.descriptor);
    }
    Ok(Pipeline {
        state,
        depth: prepared.depth,
    })
}

type Outcome = Result<Shared<Retained<MtlPipeline>>, String>;

/// A compile running on Metal's threads. Its completion handler only stores the retained
/// result; everything else happens on the graphics thread.
pub struct Compilation {
    prepared: Prepared,
    outcome: Arc<Mutex<Option<Outcome>>>,
}

impl Compilation {
    /// Starts a background compile of `prepared`.
    pub fn start(device: &Device, prepared: Prepared) -> Compilation {
        let outcome: Arc<Mutex<Option<Outcome>>> = Arc::default();
        let sink = Arc::clone(&outcome);
        let handler = RcBlock::new(move |state: *mut MtlPipeline, error: *mut NSError| {
            // SAFETY: Metal passes a valid state or null, borrowed for the call; retaining
            // takes our own reference.
            let result = match unsafe { Retained::retain(state) } {
                Some(state) => Ok(Shared(state)),
                // SAFETY: as above, for the error.
                None => Err(unsafe { Retained::retain(error) }.map_or_else(
                    || "Metal pipeline compilation failed".to_string(),
                    |e| e.localizedDescription().to_string(),
                )),
            };
            *sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        });
        // SAFETY: Metal copies the block, which owns everything it captures; the descriptor
        // is copied by Metal before the call returns.
        unsafe {
            device
                .device
                .newRenderPipelineStateWithDescriptor_completionHandler(
                    &prepared.descriptor,
                    &*handler as *const _ as *mut _,
                )
        };
        Compilation { prepared, outcome }
    }

    /// Whether the compile has finished, optionally waiting for it.
    pub fn ready(&self, wait: bool) -> bool {
        loop {
            if self
                .outcome
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
            {
                return true;
            }
            if !wait {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The finished pipeline (records it in the archive) or the failure. Call after `ready`.
    pub fn finish(self, device: &Device, archive: Option<&mut Archive>) -> Result<Pipeline, Error> {
        self.ready(true);
        let outcome = self
            .outcome
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .expect("finished compile has an outcome");
        match outcome {
            Ok(state) => {
                if let Some(archive) = archive {
                    archive.record(device, &self.prepared.descriptor);
                }
                Ok(Pipeline {
                    state: state.0,
                    depth: self.prepared.depth,
                })
            }
            Err(message) => Err(Error::Validation(format!(
                "asynchronous Metal pipeline compilation failed: {message}"
            ))),
        }
    }
}

/// Depth-stencil states for draws whose compare and write travel with the draw: one per
/// compare function and write flag.
#[derive(Default)]
pub struct DepthStates {
    states: [Option<Retained<MtlDepthState>>; 16],
}

impl DepthStates {
    pub fn get(&mut self, device: &Device, state: DepthState) -> &MtlDepthState {
        let compare = state.compare.0;
        assert!(compare <= 7, "invalid depth comparison");
        let slot = &mut self.states[compare + usize::from(state.write) * 8];
        if slot.is_none() {
            *slot = Some(depth_state(device, state).expect("Metal depth state creation failed"));
        }
        slot.as_deref().expect("depth state just made")
    }
}

/// WebGPU blend factor order (zero, one, src, one-minus-src, dst, one-minus-dst, src-alpha,
/// one-minus-src-alpha, dst-alpha, one-minus-dst-alpha, src1-alpha, one-minus-src1-alpha).
pub fn webgpu_blend_factor(index: u32) -> Option<MTLBlendFactor> {
    const FACTORS: [MTLBlendFactor; 12] = [
        MTLBlendFactor::Zero,
        MTLBlendFactor::One,
        MTLBlendFactor::SourceColor,
        MTLBlendFactor::OneMinusSourceColor,
        MTLBlendFactor::DestinationColor,
        MTLBlendFactor::OneMinusDestinationColor,
        MTLBlendFactor::SourceAlpha,
        MTLBlendFactor::OneMinusSourceAlpha,
        MTLBlendFactor::DestinationAlpha,
        MTLBlendFactor::OneMinusDestinationAlpha,
        MTLBlendFactor::Source1Alpha,
        MTLBlendFactor::OneMinusSource1Alpha,
    ];
    FACTORS.get(index as usize).copied()
}

/// WebGPU blend operation order (add, subtract, reverse subtract, min, max) is Metal's.
pub fn webgpu_blend_operation(index: u32) -> Option<MTLBlendOperation> {
    (index <= 4).then_some(MTLBlendOperation(index as usize))
}

/// WebGPU compare function order (never to always) is Metal's.
pub fn webgpu_compare(index: u32) -> Option<MTLCompareFunction> {
    (index <= 7).then_some(MTLCompareFunction(index as usize))
}

/// WebGPU write mask bits (red 1, green 2, blue 4, alpha 8) are Metal's reversed.
pub fn webgpu_write_mask(mask: u32) -> MTLColorWriteMask {
    MTLColorWriteMask(((mask & 0xf) as u8).reverse_bits() as usize >> 4)
}

/// Vertex formats in `gfx::VertexFormat` order: float32x4, float32x3, float32x2, unorm8x4.
pub fn webgpu_vertex_format(index: u32) -> Option<MTLVertexFormat> {
    match index {
        0 => Some(MTLVertexFormat::Float4),
        1 => Some(MTLVertexFormat::Float3),
        2 => Some(MTLVertexFormat::Float2),
        3 => Some(MTLVertexFormat::UChar4Normalized),
        _ => None,
    }
}
