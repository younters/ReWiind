//! SPIR-V modules, fixed descriptor layouts and graphics pipelines for dynamic rendering.
//! Port of the kept half of `zig/vulkan/pipeline.zig` and the fixed kind layouts of
//! `zig/gfx/vulkan/pipelines.zig`.
//!
//! All pipelines draw triangle lists without culling into one colour target and an optional
//! D32 depth attachment. Viewport and scissor are dynamic; depth compare and write are dynamic
//! too when the pipeline asks for it (Vulkan 1.3 devices only).

use std::ffi::CString;

use ash::vk;

use crate::device::Device;
use crate::spirv;
use crate::{Error, Result};

pub struct ShaderModule {
    pub handle: vk::ShaderModule,
    words: Vec<u32>,
}

impl ShaderModule {
    /// Creates a module from little-endian SPIR-V bytes (at most version 1.3).
    pub fn new(device: &Device, bytes: &[u8]) -> Result<Self> {
        Self::from_words(device, spirv::words(bytes)?)
    }

    /// Creates a module from SPIR-V words (at most version 1.3).
    pub fn from_words(device: &Device, words: Vec<u32>) -> Result<Self> {
        spirv::check(&words)?;
        let errors = device.validation_errors();
        let info = vk::ShaderModuleCreateInfo::default().code(&words);
        // SAFETY: the words passed the header and length checks.
        let handle = device.check(unsafe { device.raw().create_shader_module(&info, None) })?;
        if device.validation_errors() != errors {
            // SAFETY: the module is unused.
            unsafe { device.raw().destroy_shader_module(handle, None) };
            return Err(Error::Invalid("shader module rejected by validation"));
        }
        Ok(Self { handle, words })
    }

    pub fn words(&self) -> &[u32] {
        &self.words
    }

    /// Nothing may use the module after this.
    pub fn destroy(&self, device: &Device) {
        // SAFETY: pipelines keep no reference to their modules after creation.
        unsafe { device.raw().destroy_shader_module(self.handle, None) };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingKind {
    Uniform,
    /// A uniform buffer whose offset is given at bind time.
    DynamicUniform,
    SampledImage,
    Sampler,
}

impl BindingKind {
    fn descriptor(self) -> vk::DescriptorType {
        match self {
            Self::Uniform => vk::DescriptorType::UNIFORM_BUFFER,
            Self::DynamicUniform => vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC,
            Self::SampledImage => vk::DescriptorType::SAMPLED_IMAGE,
            Self::Sampler => vk::DescriptorType::SAMPLER,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LayoutBinding {
    pub binding: u32,
    pub kind: BindingKind,
    pub stages: vk::ShaderStageFlags,
}

impl LayoutBinding {
    pub fn fragment(binding: u32, kind: BindingKind) -> Self {
        Self {
            binding,
            kind,
            stages: vk::ShaderStageFlags::FRAGMENT,
        }
    }
}

/// One descriptor set layout (set 0) and the pipeline layout around it.
pub struct Layout {
    pub set: vk::DescriptorSetLayout,
    pub pipeline: vk::PipelineLayout,
    pub bindings: Vec<LayoutBinding>,
}

impl Layout {
    pub fn new(device: &Device, bindings: &[LayoutBinding]) -> Result<Self> {
        let native: Vec<_> = bindings
            .iter()
            .map(|b| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(b.binding)
                    .descriptor_type(b.kind.descriptor())
                    .descriptor_count(1)
                    .stage_flags(b.stages)
            })
            .collect();
        // SAFETY: binding numbers are distinct (checked by the callers' fixed lists).
        let set = device.check(unsafe {
            device.raw().create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&native),
                None,
            )
        })?;
        let sets = [set];
        // SAFETY: the set layout was just created from this device.
        let pipeline = unsafe {
            device.raw().create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&sets),
                None,
            )
        };
        let pipeline = match device.check(pipeline) {
            Ok(pipeline) => pipeline,
            Err(error) => {
                // SAFETY: unused.
                unsafe { device.raw().destroy_descriptor_set_layout(set, None) };
                return Err(error);
            }
        };
        Ok(Self {
            set,
            pipeline,
            bindings: bindings.to_vec(),
        })
    }

    /// The GX convention: the uniform block (dynamic offset) at 0, map textures at 1–8,
    /// samplers at 9–16, minification samplers at 25–32; with replacements, replacement
    /// textures at 17–24; with packed logic, the destination snapshot after them.
    pub fn gx_bindings(replacements: bool, packed_logic: bool) -> Vec<LayoutBinding> {
        let mut out = vec![LayoutBinding::fragment(0, BindingKind::DynamicUniform)];
        for map in 0..8 {
            out.push(LayoutBinding::fragment(1 + map, BindingKind::SampledImage));
            out.push(LayoutBinding::fragment(9 + map, BindingKind::Sampler));
            out.push(LayoutBinding::fragment(25 + map, BindingKind::Sampler));
        }
        if replacements {
            out.extend((0..8).map(|i| LayoutBinding::fragment(17 + i, BindingKind::SampledImage)));
        }
        if packed_logic {
            out.push(LayoutBinding::fragment(
                if replacements { 33 } else { 17 },
                BindingKind::SampledImage,
            ));
        }
        out
    }

    /// Fills: parameters at 0.
    pub fn fill_bindings() -> Vec<LayoutBinding> {
        vec![LayoutBinding::fragment(0, BindingKind::Uniform)]
    }

    /// EFB copies: colour at 0, depth at 1, parameters at 2.
    pub fn copy_bindings() -> Vec<LayoutBinding> {
        vec![
            LayoutBinding::fragment(0, BindingKind::SampledImage),
            LayoutBinding::fragment(1, BindingKind::SampledImage),
            LayoutBinding::fragment(2, BindingKind::Uniform),
        ]
    }

    pub fn destroy(self, device: &Device) {
        // SAFETY: no pipeline or pending command uses the layouts any more.
        unsafe {
            device.raw().destroy_pipeline_layout(self.pipeline, None);
            device.raw().destroy_descriptor_set_layout(self.set, None);
        }
    }
}

#[derive(Clone, Copy)]
pub struct VertexAttribute {
    /// `R32G32B32A32_SFLOAT`, `R32G32B32_SFLOAT`, `R32G32_SFLOAT` or `R8G8B8A8_UNORM`.
    pub format: vk::Format,
    pub offset: u32,
    pub location: u32,
}

#[derive(Clone, Copy)]
pub struct VertexLayout<'a> {
    pub stride: u32,
    pub attributes: &'a [VertexAttribute],
}

#[derive(Clone, Copy)]
pub struct Blend {
    pub color_src: vk::BlendFactor,
    pub color_dst: vk::BlendFactor,
    pub color_op: vk::BlendOp,
    pub alpha_src: vk::BlendFactor,
    pub alpha_dst: vk::BlendFactor,
    pub alpha_op: vk::BlendOp,
}

#[derive(Clone, Copy)]
pub struct Depth {
    pub compare: vk::CompareOp,
    pub write: bool,
}

pub struct GraphicsDesc<'a> {
    pub module: &'a ShaderModule,
    pub vertex_entry: &'a str,
    pub fragment_entry: &'a str,
    /// Named fragment specialization constants.
    pub constants: &'a [(&'a str, f64)],
    pub color_format: vk::Format,
    pub samples: u32,
    pub write_mask: vk::ColorComponentFlags,
    pub blend: Option<Blend>,
    pub logic_op: Option<vk::LogicOp>,
    /// Present for pipelines used in passes with a depth attachment.
    pub depth: Option<Depth>,
    /// Depth compare and write are set per draw (Vulkan 1.3).
    pub dynamic_depth: bool,
    /// None for the full-target triangle of utility pipelines, which reads no vertices.
    pub vertex: Option<VertexLayout<'a>>,
    pub layout: vk::PipelineLayout,
}

pub struct Pipeline {
    pub handle: vk::Pipeline,
    pub layout: vk::PipelineLayout,
    pub dynamic_depth: bool,
    pub stride: u32,
}

impl Pipeline {
    pub fn new(device: &Device, desc: &GraphicsDesc<'_>, cache: vk::PipelineCache) -> Result<Self> {
        if !matches!(desc.samples, 1 | 2 | 4 | 8) {
            return Err(Error::Invalid("pipeline sample count"));
        }
        if desc.dynamic_depth && !device.features().dynamic_depth {
            return Err(Error::Unsupported("dynamic depth state"));
        }
        if desc.color_format == vk::Format::D32_SFLOAT {
            return Err(Error::Invalid("colour target format"));
        }
        let words = desc.module.words();
        let vertex_name =
            CString::new(desc.vertex_entry).map_err(|_| Error::Invalid("entry point name"))?;
        let fragment_name =
            CString::new(desc.fragment_entry).map_err(|_| Error::Invalid("entry point name"))?;

        let mut entries = Vec::with_capacity(desc.constants.len());
        let mut data = Vec::with_capacity(desc.constants.len());
        for (index, &(name, value)) in desc.constants.iter().enumerate() {
            let constant = spirv::constant(words, name, value)?;
            if entries
                .iter()
                .any(|e: &vk::SpecializationMapEntry| e.constant_id == constant.id)
            {
                return Err(Error::Invalid("duplicate specialization constant"));
            }
            entries.push(vk::SpecializationMapEntry {
                constant_id: constant.id,
                offset: (index * 4) as u32,
                size: 4,
            });
            data.push(constant.bits);
        }
        let data_bytes: Vec<u8> = data.iter().flat_map(|w| w.to_ne_bytes()).collect();
        let specialization = vk::SpecializationInfo::default()
            .map_entries(&entries)
            .data(&data_bytes);
        let mut fragment_stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(desc.module.handle)
            .name(&fragment_name);
        if !entries.is_empty() {
            fragment_stage = fragment_stage.specialization_info(&specialization);
        }
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(desc.module.handle)
                .name(&vertex_name),
            fragment_stage,
        ];

        let limits = device.limits();
        let mut bindings = Vec::new();
        let mut attributes: Vec<vk::VertexInputAttributeDescription> = Vec::new();
        let mut stride = 0;
        if let Some(vertex) = desc.vertex {
            if vertex.stride % 4 != 0 || vertex.stride > limits.max_vertex_input_binding_stride {
                return Err(Error::Invalid("vertex stride"));
            }
            if vertex.stride == 0
                && !vertex.attributes.is_empty()
                && !device.features().zero_vertex_stride
            {
                return Err(Error::Unsupported("zero vertex stride"));
            }
            let interfaces = spirv::vertex_interfaces(words, desc.vertex_entry)?;
            for attribute in vertex.attributes {
                let size = match attribute.format {
                    vk::Format::R32G32B32A32_SFLOAT => 16,
                    vk::Format::R32G32B32_SFLOAT => 12,
                    vk::Format::R32G32_SFLOAT => 8,
                    vk::Format::R8G8B8A8_UNORM => 4,
                    _ => return Err(Error::Invalid("vertex attribute format")),
                };
                if attribute.location >= limits.max_vertex_input_attributes
                    || attribute.offset % 4 != 0
                    || attribute.offset > limits.max_vertex_input_attribute_offset
                    || (vertex.stride != 0 && attribute.offset + size > vertex.stride)
                    || attributes.iter().any(|a| a.location == attribute.location)
                {
                    return Err(Error::Invalid("vertex attribute"));
                }
                // The renderer packs one layout for several shaders; each takes what it reads.
                if !spirv::has_vertex_input(words, interfaces, attribute.location) {
                    continue;
                }
                attributes.push(vk::VertexInputAttributeDescription {
                    location: attribute.location,
                    binding: 0,
                    format: attribute.format,
                    offset: attribute.offset,
                });
            }
            bindings.push(vk::VertexInputBindingDescription {
                binding: 0,
                stride: vertex.stride,
                input_rate: vk::VertexInputRate::VERTEX,
            });
            stride = vertex.stride;
        }
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&bindings)
            .vertex_attribute_descriptions(&attributes);
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
            .line_width(1.0);
        let sample_shading = spirv::uses_sample_rate_shading(words);
        if sample_shading && !device.features().sample_rate_shading {
            return Err(Error::Unsupported("sample-rate shading"));
        }
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::from_raw(desc.samples))
            .sample_shading_enable(sample_shading && desc.samples > 1)
            .min_sample_shading(1.0);
        let depth = desc.depth.unwrap_or(Depth {
            compare: vk::CompareOp::ALWAYS,
            write: false,
        });
        let depth_state = vk::PipelineDepthStencilStateCreateInfo::default()
            .depth_test_enable(desc.depth.is_some())
            .depth_write_enable(depth.write)
            .depth_compare_op(depth.compare);
        let mut attachment =
            vk::PipelineColorBlendAttachmentState::default().color_write_mask(desc.write_mask);
        if let Some(blend) = desc.blend {
            attachment = attachment
                .blend_enable(true)
                .src_color_blend_factor(blend.color_src)
                .dst_color_blend_factor(blend.color_dst)
                .color_blend_op(blend.color_op)
                .src_alpha_blend_factor(blend.alpha_src)
                .dst_alpha_blend_factor(blend.alpha_dst)
                .alpha_blend_op(blend.alpha_op);
        }
        if desc.logic_op.is_some() && !device.features().logic_op {
            return Err(Error::Unsupported("logicOp"));
        }
        let attachments = [attachment];
        let blend = vk::PipelineColorBlendStateCreateInfo::default()
            .logic_op_enable(desc.logic_op.is_some())
            .logic_op(desc.logic_op.unwrap_or(vk::LogicOp::CLEAR))
            .attachments(&attachments);
        let dynamic_states = [
            vk::DynamicState::VIEWPORT,
            vk::DynamicState::SCISSOR,
            vk::DynamicState::DEPTH_COMPARE_OP,
            vk::DynamicState::DEPTH_WRITE_ENABLE,
        ];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default()
            .dynamic_states(&dynamic_states[..if desc.dynamic_depth { 4 } else { 2 }]);
        let color_formats = [desc.color_format];
        let mut rendering = vk::PipelineRenderingCreateInfo::default()
            .color_attachment_formats(&color_formats)
            .depth_attachment_format(if desc.depth.is_some() {
                vk::Format::D32_SFLOAT
            } else {
                vk::Format::UNDEFINED
            });
        let info = vk::GraphicsPipelineCreateInfo::default()
            .push_next(&mut rendering)
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&rasterization)
            .multisample_state(&multisample)
            .depth_stencil_state(&depth_state)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(desc.layout)
            .base_pipeline_index(-1);
        let errors = device.validation_errors();
        // SAFETY: every pointer in `info` refers to locals that outlive the call; the layout and
        // module belong to this device.
        let created = unsafe { device.raw().create_graphics_pipelines(cache, &[info], None) };
        let handle = device.check(created.map_err(|(_, code)| code))?[0];
        if device.validation_errors() != errors {
            // SAFETY: unused.
            unsafe { device.raw().destroy_pipeline(handle, None) };
            return Err(Error::Invalid("pipeline rejected by validation"));
        }
        Ok(Self {
            handle,
            layout: desc.layout,
            dynamic_depth: desc.dynamic_depth,
            stride,
        })
    }

    pub fn destroy(self, device: &Device) {
        // SAFETY: the caller guarantees no pending command uses the pipeline.
        unsafe { device.raw().destroy_pipeline(self.handle, None) };
    }
}
