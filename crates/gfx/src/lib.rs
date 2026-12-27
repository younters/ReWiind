//! The backend-neutral graphics interface (docs/rust-no-wgpu.md, section 1; the design is
//! `docs/zig-graphics-architecture.md` sections 3 and 4 on `origin/zig/port`).
//!
//! A back end makes objects at once by calls ([`Backend::create_texture`] and friends) and
//! hands out ids for them. The renderer writes bytes into memory a back end reserved for a
//! [`List`] ([`Span`]) and records one list per submission. [`Backend::submit`] runs it.
//! The back end is a type parameter of the renderer, so calls are direct.
//!
//! This crate has no unsafe code and no dependencies on any graphics API, so the list format
//! is shared by every back end and by the JavaScript side of the browser executor.
#![forbid(unsafe_code)]

mod backend;
mod ids;
mod list;
pub mod null;

pub use backend::{Backend, Settled, Settlement, Waiter};
pub use ids::{Id, Ids, Pipeline, ReadSlot, Sampler, Shader, Texture};
pub use list::{
    Blit, Copy, Draw, DrawSplit, Fill, Geometry, HostRings, List, Overlay, Present, Read, Reader,
    Record, TextureRecord, Upload, validate,
};

/// Increases by one per submission. 0 means "nothing submitted". A back end's queue runs
/// submissions in order, so a completed serial means every earlier one has completed.
pub type Serial = u64;

// ---------------------------------------------------------------------------------------
// Callbacks and errors

/// The outcome of an asynchronous call. The numbers equal WebGPU's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum Status {
    Ok = 0,
    Validation = 1,
    OutOfMemory = 2,
    Internal = 3,
    Failed = -1,
}

impl Status {
    pub fn from_word(value: i32) -> Self {
        match value {
            0 => Self::Ok,
            1 => Self::Validation,
            2 => Self::OutOfMemory,
            3 => Self::Internal,
            _ => Self::Failed,
        }
    }
}

/// Which errors an error scope catches (WebGPU's filters; native back ends report
/// allocation failures as `OutOfMemory`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorFilter {
    Validation = 0,
    OutOfMemory = 1,
    Internal = 2,
}

// ---------------------------------------------------------------------------------------
// Capabilities and profiles

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    Wgsl,
    Msl,
    Spirv,
}

/// A device limit the renderer sizes things by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Limit {
    MaxTextureSize,
    UniformAlignment,
}

/// What a back end is, known at compile time ([`Backend::KIND`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    pub language: Language,
    /// [`Backend::wait`] blocks until a serial completes (native). The browser instead
    /// settles reads and work-done callbacks later.
    pub blocking_wait: bool,
    /// [`Backend::reserve`] returns memory the GPU reads directly (no copy at submission).
    pub mapped_rings: bool,
    pub background_compile: bool,
    /// The presenter thread acquires and presents, not the graphics thread.
    pub presenter_thread: bool,
}

/// What a device can do, queried at start-up ([`Backend::caps`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    // Pixel-preserving capabilities and policy choices.
    pub flush_atom: u32,
    pub cached_reads: bool,
    /// A setting, not a limit: 3 on Metal and 2 on Vulkan by default.
    pub frames_in_flight: u8,
    pub uniform_alignment: u16,
    pub copy_row_alignment: u16,
    pub pipeline_cache: bool,
    pub separate_depth_state: bool,
    pub depthless_passes: bool,
    pub tiled: bool,
    pub push_descriptors: bool,

    // Needed by the reference profile itself.
    pub sample_rate_shading: bool,
    pub max_texture_size: u32,

    // Can change pixels: used only in the native profile.
    /// Bit n: 2^n samples.
    pub sample_counts: u8,
    pub early_fragment_tests: bool,
    pub dual_source_blend: bool,
    /// Logic operations between a shader's output and the target's bits, in the pipeline or,
    /// for MSL, in the shader. What the hardware does, so the renderer uses it in both
    /// profiles.
    pub logic_op: bool,
    pub framebuffer_fetch: bool,
    pub raster_order_groups: bool,
}

impl Default for Caps {
    fn default() -> Self {
        Self {
            flush_atom: 0,
            cached_reads: true,
            frames_in_flight: 1,
            uniform_alignment: 256,
            copy_row_alignment: 256,
            pipeline_cache: false,
            separate_depth_state: false,
            depthless_passes: true,
            tiled: false,
            push_descriptors: false,
            sample_rate_shading: true,
            max_texture_size: 8192,
            sample_counts: 0b101,
            early_fragment_tests: false,
            dual_source_blend: false,
            logic_op: false,
            framebuffer_fetch: false,
            raster_order_groups: false,
        }
    }
}

/// `Reference` renders what the former wgpu renderer rendered, byte for byte; `Native` may use
/// capabilities that change pixels. The default stays `Reference` until the native gates
/// pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Profile {
    #[default]
    Reference,
    Native,
}

impl Caps {
    /// The capabilities the renderer plans with: in the reference profile every
    /// pixel-changing capability is off and sample counts are those WebGPU offers.
    pub fn effective(self, profile: Profile) -> Self {
        let mut caps = self;
        if profile == Profile::Reference {
            caps.separate_depth_state = false;
            caps.raster_order_groups = false;
            caps.sample_counts &= 0b101;
            caps.early_fragment_tests = false;
            caps.dual_source_blend = false;
            caps.framebuffer_fetch = false;
        }
        caps
    }
}

// ---------------------------------------------------------------------------------------
// Memory

/// The rings a list reserves memory from. Read-back destinations are read slots instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ring {
    Vertex = 0,
    Index = 1,
    Uniform = 2,
    Upload = 3,
}

impl Ring {
    pub const ALL: [Ring; 4] = [Ring::Vertex, Ring::Index, Ring::Uniform, Ring::Upload];
}

/// Memory reserved in a list for the renderer to write once, named in that list's records
/// by `chunk` and `offset`. Its bytes are reached through [`Backend::span_mut`] until the
/// list is submitted or cleared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Span {
    pub ring: Ring,
    pub chunk: u32,
    pub offset: u32,
    pub len: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReadState {
    Idle,
    Pending,
    Ready,
    Failed,
}

// ---------------------------------------------------------------------------------------
// Descriptions

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Format {
    #[default]
    Rgba8 = 0,
    Bgra8 = 1,
    Depth32f = 2,
    /// RGBA8 whose samples decode sRGB to linear.
    Rgba8Srgb = 3,
}

impl Format {
    pub fn from_word(value: u32) -> Option<Self> {
        [Self::Rgba8, Self::Bgra8, Self::Depth32f, Self::Rgba8Srgb]
            .get(value as usize)
            .copied()
    }
}

/// What a texture is used for, as bits of one word.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Roles(pub u32);

impl Roles {
    pub const TARGET: Self = Self(1);
    pub const SAMPLED: Self = Self(2);
    pub const COPY_SOURCE: Self = Self(4);
    pub const COPY_DEST: Self = Self(8);
    /// Contents must read as zero before the first write. Only the EFB needs it.
    pub const ZEROED: Self = Self(16);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for Roles {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureDesc {
    pub width: u32,
    pub height: u32,
    pub levels: u32,
    pub samples: u32,
    pub format: Format,
    pub roles: Roles,
}

impl TextureDesc {
    /// A single-level, single-sample RGBA8 texture.
    pub fn new(width: u32, height: u32, roles: Roles) -> Self {
        Self {
            width,
            height,
            levels: 1,
            samples: 1,
            format: Format::Rgba8,
            roles,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Aspect {
    #[default]
    All = 0,
    Depth = 1,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn sized(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    pub fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// The smallest rectangle around both. An empty one adds nothing.
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Self {
            x,
            y,
            width: (self.x + self.width).max(other.x + other.width) - x,
            height: (self.y + self.height).max(other.y + other.height) - y,
        }
    }

    /// The part in both, empty when they share nothing.
    pub fn intersection(self, other: Self) -> Self {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        Self {
            x,
            y,
            width: (self.x + self.width)
                .min(other.x + other.width)
                .saturating_sub(x),
            height: (self.y + self.height)
                .min(other.y + other.height)
                .saturating_sub(y),
        }
    }
}

/// How a pass starts with an attachment's contents.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Start {
    #[default]
    Load = 0,
    Clear = 1,
    Discard = 2,
}

/// What a pass leaves in an attachment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum End {
    #[default]
    Keep = 0,
    Discard = 1,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PassDesc {
    pub colour: Texture,
    pub colour_mip: u32,
    pub depth: Texture,
    pub colour_start: Start,
    pub colour_end: End,
    pub clear_colour: [f64; 4],
    pub depth_start: Start,
    pub depth_end: End,
    pub clear_depth: f32,
    /// The part of the target the pass's scissors stay inside, or an empty rectangle for all
    /// of it. Pixels outside keep their contents, so a tiled GPU need not load and store them.
    /// A pass with an area loads its attachments.
    pub area: Rect,
}

impl PassDesc {
    /// A pass that loads and keeps `colour` and, unless it is `Texture::NONE`, `depth`.
    pub fn load(colour: Texture, depth: Texture) -> Self {
        Self {
            colour,
            colour_mip: 0,
            depth,
            colour_start: Start::Load,
            colour_end: End::Keep,
            clear_colour: [0.0; 4],
            depth_start: Start::Load,
            depth_end: End::Keep,
            clear_depth: 0.0,
            area: Rect::default(),
        }
    }
}

/// The comparison functions, numbered as WebGPU's (never to always).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CompareFunction {
    Never = 0,
    Less = 1,
    Equal = 2,
    LessEqual = 3,
    Greater = 4,
    NotEqual = 5,
    GreaterEqual = 6,
    #[default]
    Always = 7,
}

impl CompareFunction {
    pub const ALL: [Self; 8] = [
        Self::Never,
        Self::Less,
        Self::Equal,
        Self::LessEqual,
        Self::Greater,
        Self::NotEqual,
        Self::GreaterEqual,
        Self::Always,
    ];
}

/// Depth compare and write. Back ends without separate depth state ignore it: their
/// pipeline already contains it. Packed in one word: compare in bits 0–7, write in bit 8.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DepthState {
    pub compare: CompareFunction,
    pub write: bool,
}

impl DepthState {
    pub fn word(self) -> u32 {
        self.compare as u32 | u32::from(self.write) << 8
    }

    pub fn from_word(word: u32) -> Self {
        Self {
            compare: CompareFunction::ALL[(word & 7) as usize],
            write: word & 0x100 != 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryKind {
    Texture = 0,
    Sampler = 1,
    Uniform = 2,
    Params = 3,
}

/// One binding of a `bind` or `blit` record. Textures name a mip range; uniforms a ring
/// range whose offset is the dynamic offset's base (`uniforms` adds to it); `Params` the
/// parameter words of the record it is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
    pub binding: u32,
    pub kind: EntryKind,
    pub id: u32,
    /// Texture: base mip. Uniform: chunk.
    pub a: u32,
    /// Texture: mip count (0 for all). Uniform: size.
    pub b: u32,
}

impl Entry {
    pub fn texture(binding: u32, id: Texture, base_mip: u32, mip_count: u32) -> Self {
        Self {
            binding,
            kind: EntryKind::Texture,
            id: id.word(),
            a: base_mip,
            b: mip_count,
        }
    }

    pub fn sampler(binding: u32, id: Sampler) -> Self {
        Self {
            binding,
            kind: EntryKind::Sampler,
            id: id.word(),
            a: 0,
            b: 0,
        }
    }

    pub fn uniform(binding: u32, chunk: u32, size: u32) -> Self {
        Self {
            binding,
            kind: EntryKind::Uniform,
            id: 0,
            a: chunk,
            b: size,
        }
    }

    pub fn params(binding: u32) -> Self {
        Self {
            binding,
            kind: EntryKind::Params,
            id: 0,
            a: 0,
            b: 0,
        }
    }
}

pub const MAX_ENTRIES: usize = 33;
pub const MAX_BLIT_ENTRIES: usize = 4;
pub const MAX_PARAMS: usize = 16;

/// What a pipeline is for. Every pipeline lists its bindings explicitly
/// ([`PipelineDesc::bindings`]); the kinds' conventional layouts come from
/// [`Binding::gx`], [`Binding::fill`] and [`Binding::copy`]. No layout is reflected from a
/// shader.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PipelineKind {
    Gx = 0,
    Fill = 1,
    Copy = 2,
    Blit = 3,
}

/// How a shader reads a texture binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureSample {
    /// Filterable float (RGBA8 images).
    Float,
    /// Float read with `textureLoad` only (the EFB colour, which may be multisampled).
    UnfilterableFloat,
    /// A depth texture read with `textureLoad`.
    Depth,
}

/// One binding of a pipeline's single bind group, visible to the fragment stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BindingType {
    Texture {
        sample: TextureSample,
        multisampled: bool,
    },
    /// A filtering sampler.
    Sampler,
    /// A uniform buffer; `dynamic` takes its offset from the `uniforms` record.
    Uniform { dynamic: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Binding {
    pub binding: u32,
    pub ty: BindingType,
}

impl Binding {
    pub const fn new(binding: u32, ty: BindingType) -> Self {
        Self { binding, ty }
    }

    pub const fn image(binding: u32) -> Self {
        Self::new(
            binding,
            BindingType::Texture {
                sample: TextureSample::Float,
                multisampled: false,
            },
        )
    }

    /// GX: the uniform block (dynamic offset) at 0, textures 1–8, samplers 9–16, each
    /// map's minification sampler (explicit levels) at 25–32 and, with texture
    /// replacements, replacement textures at 17–24.
    pub fn gx(replacements: bool) -> Vec<Self> {
        let mut bindings = vec![Self::new(0, BindingType::Uniform { dynamic: true })];
        for map in 0..8 {
            bindings.push(Self::image(1 + map));
            bindings.push(Self::new(9 + map, BindingType::Sampler));
            bindings.push(Self::new(25 + map, BindingType::Sampler));
            if replacements {
                bindings.push(Self::image(17 + map));
            }
        }
        bindings
    }

    /// Fill: the record's parameters at 0.
    pub fn fill() -> Vec<Self> {
        vec![Self::new(0, BindingType::Uniform { dynamic: false })]
    }

    /// EFB copy: the EFB colour at 0 (multisampled when the EFB is), the EFB depth at 1 and
    /// the record's parameters at 2.
    pub fn copy(multisampled: bool) -> Vec<Self> {
        vec![
            Self::new(
                0,
                BindingType::Texture {
                    sample: TextureSample::UnfilterableFloat,
                    multisampled,
                },
            ),
            Self::new(
                1,
                BindingType::Texture {
                    sample: TextureSample::Depth,
                    multisampled: false,
                },
            ),
            Self::new(2, BindingType::Uniform { dynamic: false }),
        ]
    }
}

/// Shader code in the back end's [`Kind::language`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShaderCode<'a> {
    Text(&'a str),
    SpirV(&'a [u32]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlendFactor {
    Zero,
    One,
    Src,
    OneMinusSrc,
    Dst,
    OneMinusDst,
    SrcAlpha,
    OneMinusSrcAlpha,
    DstAlpha,
    OneMinusDstAlpha,
    Src1Alpha,
    OneMinusSrc1Alpha,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlendOperation {
    Add,
    Subtract,
    ReverseSubtract,
    Min,
    Max,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlendComponent {
    pub src_factor: BlendFactor,
    pub dst_factor: BlendFactor,
    pub operation: BlendOperation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlendState {
    pub color: BlendComponent,
    pub alpha: BlendComponent,
}

/// Colour write mask bits.
pub mod color_write {
    pub const R: u32 = 1;
    pub const G: u32 = 2;
    pub const B: u32 = 4;
    pub const A: u32 = 8;
    pub const ALL: u32 = R | G | B | A;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VertexFormat {
    Float32x4,
    Float32x3,
    Float32x2,
    Unorm8x4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VertexAttribute {
    pub format: VertexFormat,
    pub offset: u32,
    pub location: u32,
}

/// One vertex buffer, stepped per vertex.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VertexLayout {
    pub stride: u32,
    pub attributes: Vec<VertexAttribute>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AddressMode {
    #[default]
    ClampToEdge,
    Repeat,
    MirrorRepeat,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FilterMode {
    #[default]
    Nearest,
    Linear,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplerDesc {
    pub address_u: AddressMode,
    pub address_v: AddressMode,
    pub mag: FilterMode,
    pub min: FilterMode,
    pub mipmap: FilterMode,
    pub lod_min: f32,
    pub lod_max: f32,
    pub max_anisotropy: u16,
}

impl Default for SamplerDesc {
    fn default() -> Self {
        Self {
            address_u: AddressMode::ClampToEdge,
            address_v: AddressMode::ClampToEdge,
            mag: FilterMode::Nearest,
            min: FilterMode::Nearest,
            mipmap: FilterMode::Nearest,
            lod_min: 0.0,
            lod_max: 32.0,
            max_anisotropy: 1,
        }
    }
}

/// What a pipeline is made from: triangle lists, no culling, one colour target.
#[derive(Clone, Debug, PartialEq)]
pub struct PipelineDesc {
    pub kind: PipelineKind,
    /// A shader in the back end's language holding both entry points.
    pub shader: Shader,
    pub vertex_entry: String,
    pub fragment_entry: String,
    /// Pipeline-overridable constants by name.
    pub constants: Vec<(String, f64)>,
    pub format: Format,
    pub write_mask: u32,
    pub samples: u32,
    /// `None` for a pipeline used in passes without a depth attachment.
    pub depth: Option<DepthState>,
    pub blend: Option<BlendState>,
    /// The GX logic operation (02b-gx-registers 6.8) between the shader's output and the
    /// target's bits, or 0; only with [`Caps::logic_op`]. MSL shaders apply it themselves.
    pub logic_op: u8,
    /// The pipeline's one bind group, in binding order.
    pub bindings: Vec<Binding>,
    /// `None` for the full-target triangle of the utility pipelines, which reads no vertices.
    pub vertex: Option<VertexLayout>,
}

impl PipelineDesc {
    pub fn new(
        kind: PipelineKind,
        shader: Shader,
        vertex_entry: &str,
        fragment_entry: &str,
        bindings: Vec<Binding>,
    ) -> Self {
        Self {
            kind,
            shader,
            vertex_entry: vertex_entry.into(),
            fragment_entry: fragment_entry.into(),
            constants: Vec::new(),
            format: Format::Rgba8,
            write_mask: color_write::ALL,
            samples: 1,
            depth: None,
            blend: None,
            logic_op: 0,
            bindings,
            vertex: None,
        }
    }
}

#[cfg(test)]
mod tests;
