use std::collections::HashMap;

use alchemii_gfx::{
    self as gfx, Backend, Binding, BindingType, CompareFunction, DepthState, Entry, FilterMode,
    Format, List, PassDesc, PipelineDesc, PipelineKind, Roles, SamplerDesc, Start, color_write,
};
use alchemii_render::{Clear, Copy, HEIGHT, Image, Present, Range, Rect, WIDTH};

use crate::{
    Picture, images,
    owned::{ImageView, OwnedTexture},
    pipeline,
};

const COLOR: u32 = color_write::R | color_write::G | color_write::B;
const ALPHA: u32 = color_write::A;

const TRIANGLE: &str = "
@vertex
fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let xy = array(vec2<f32>(-1., -1.), vec2<f32>(3., -1.), vec2<f32>(-1., 3.))[i];
    return vec4<f32>(xy, 0., 1.);
}
";

const CROP_COPY: &str = "
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var<uniform> scale: vec4<u32>;
@fragment
fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let source_pixel = vec2<u32>(position.xy) * scale.x + vec2<u32>(scale.x / 2u);
    return textureLoad(source, vec2<i32>(source_pixel), 0);
}
";

const FILL: &str = "
struct Fill {
    colour: vec4<f32>,
    depth: vec4<f32>,
}
struct Result {
    @location(0) colour: vec4<f32>,
    @builtin(frag_depth) depth: f32,
}
@group(0) @binding(0) var<uniform> fill: Fill;
@fragment
fn fragment() -> Result {
    return Result(fill.colour, fill.depth.x);
}
";

/// [`FILL`] for a render pass without the depth buffer: WebGPU rejects a pipeline whose shader
/// outputs `frag_depth` when it has no depth attachment. Its bindings are the same.
const COLOUR_FILL: &str = "
struct Fill {
    colour: vec4<f32>,
    depth: vec4<f32>,
}
@group(0) @binding(0) var<uniform> fill: Fill;
@fragment
fn fragment() -> @location(0) vec4<f32> {
    return fill.colour;
}
";

const PRESENT: &str = "
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var image_sampler: sampler;
override srgb: bool = false;
struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}
@vertex
fn vertex(@builtin(vertex_index) i: u32) -> Vertex {
    let xy = array(vec2<f32>(-1., -1.), vec2<f32>(3., -1.), vec2<f32>(-1., 3.))[i];
    return Vertex(vec4<f32>(xy, 0., 1.), xy * vec2<f32>(0.5, -0.5) + 0.5);
}
@fragment
fn fragment(in: Vertex) -> @location(0) vec4<f32> {
    let pixel = textureSample(source, image_sampler, in.uv);
    if (srgb) {
        let v = pixel.rgb;
        return vec4<f32>(select(v / 12.92, pow((v + 0.055) / 1.055, vec3(2.4)), v >= vec3(0.04045)), 1.);
    }
    return vec4<f32>(pixel.rgb, 1.);
}
";

const WEAVE: &str = "
@group(0) @binding(0) var top_field: texture_2d<f32>;
@group(0) @binding(1) var image_sampler: sampler;
@group(0) @binding(2) var bottom_field: texture_2d<f32>;
override srgb: bool = false;
struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}
@vertex
fn vertex(@builtin(vertex_index) i: u32) -> Vertex {
    let xy = array(vec2<f32>(-1., -1.), vec2<f32>(3., -1.), vec2<f32>(-1., 3.))[i];
    return Vertex(vec4<f32>(xy, 0., 1.), xy * vec2<f32>(0.5, -0.5) + 0.5);
}
@fragment
fn fragment(in: Vertex) -> @location(0) vec4<f32> {
    let height = textureDimensions(top_field).y;
    let row = min(u32(in.uv.y * f32(height * 2u)), height * 2u - 1u);
    let uv = vec2(in.uv.x, (f32(row / 2u) + 0.5) / f32(height));
    var pixel: vec4<f32>;
    if (row % 2u == 0u) {
        pixel = textureSampleLevel(top_field, image_sampler, uv, 0.);
    } else {
        pixel = textureSampleLevel(bottom_field, image_sampler, uv, 0.);
    }
    if (srgb) {
        let v = pixel.rgb;
        return vec4<f32>(select(v / 12.92, pow((v + 0.055) / 1.055, vec3(2.4)), v >= vec3(0.04045)), 1.);
    }
    return vec4<f32>(pixel.rgb, 1.);
}
";

const FIELD: &str = "
@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var<uniform> rows: vec4<u32>;
@fragment
fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let xy = vec2<u32>(position.xy);
    let y = (rows.x + xy.y / rows.z * rows.y) * rows.z + xy.y % rows.z;
    return textureLoad(source, vec2<i32>(vec2<u32>(xy.x, y)), 0);
}
";

const JOIN: &str = "
@group(0) @binding(0) var source: texture_2d<f32>;
// The first row, the row step, the scale and the line where the second image takes over, then
// the second image's first row and step.
@group(0) @binding(1) var<uniform> rows: array<vec4<u32>, 2>;
@group(0) @binding(2) var lower: texture_2d<f32>;
@fragment
fn fragment(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let xy = vec2<u32>(position.xy);
    let scale = rows[0].z;
    let line = xy.y / scale;
    if line < rows[0].w {
        let y = (rows[0].x + line * rows[0].y) * scale + xy.y % scale;
        return textureLoad(source, vec2<i32>(vec2<u32>(xy.x, y)), 0);
    }
    let y = (rows[1].x + (line - rows[0].w) * rows[1].y) * scale + xy.y % scale;
    return textureLoad(lower, vec2<i32>(vec2<u32>(xy.x, y)), 0);
}
";

const COPY_CONSTANTS: [&str; 7] = [
    "efb_scale",
    "copy_step",
    "frame_scale",
    "source_format",
    "copy_format",
    "copy_control",
    "copy_filter",
];

// Generate the native shader once at renderer creation. Refer directly
// to the overrides, leaving no uniform selects for the driver to fold.
#[cfg(not(target_arch = "wasm32"))]
fn specialised_copy() -> String {
    let mut body = include_str!("copy.wgsl").to_owned();
    for name in COPY_CONSTANTS {
        body = body.replace(&format!("current_{name}()"), name);
    }
    let parameters =
        include_str!("copy-parameters.wgsl").replace("override dynamic_copy: bool = false;\n", "");
    format!("{parameters}\n{body}")
}

const SINGLE_COLOUR: &str = "
@group(0) @binding(0) var colour: texture_2d<f32>;
fn read_colour(at: vec2<i32>) -> vec4<u32> {
    return decode_colour(textureLoad(colour, at, 0));
}
";

const MULTISAMPLED_COLOUR: &str = "
@group(0) @binding(0) var colour: texture_multisampled_2d<f32>;
fn read_colour(at: vec2<i32>) -> vec4<u32> {
    let count = textureNumSamples(colour);
    var sum = vec4<u32>(0u);
    for (var sample = 0u; sample < count; sample += 1u) {
        sum += decode_colour(textureLoad(colour, at, i32(sample)));
    }
    return (sum + count / 2u) / count;
}
";

/// The EFB a copy reads: its colour and depth textures and its scale.
#[derive(Clone, Copy)]
pub struct Target {
    pub colour: gfx::Texture,
    pub depth: gfx::Texture,
    pub scale: u32,
}

#[derive(PartialEq, Eq)]
enum Layout {
    Frame,
    Texture { format: u32, tight: bool },
}

struct Retained<B: Backend> {
    pending_ram: bool,
    range: Range,
    stride: u32,
    game_size: [u32; 2],
    layout: Layout,
    texture: OwnedTexture<B>,
    wide_scale: Option<u32>,
}

/// What a copy pipeline is specialized for: the EFB scale, the half-size step, the vertical
/// scale, the EFB pixel format, the copy format (16 for a frame copy), the copy control
/// bits 0, 1, 7, 8 and 15, and whether the vertical filter weighs the rows above and below
/// (see `copy.wgsl`).
type CopyKey = [u32; 7];
/// Copy pipelines kept at most; a new kind of copy beyond them starts the set afresh.
const MAX_COPY_PIPELINES: usize = 64;

/// Fill pipelines by colour mask, depth write, depth test, samples and whether the render
/// pass has the depth buffer.
type FillKey = (u32, bool, CompareFunction, u32, bool);

/// Lines taken from rows of a texture: every `step`th from `first` on.
struct Rows<B: Backend> {
    texture: OwnedTexture<B>,
    first: u32,
    step: u32,
    lines: u32,
}

pub struct Blitter<B: Backend> {
    gfx: B,
    fill_shader: gfx::Shader,
    /// The fill shader without a depth output, for render passes without the depth buffer.
    colour_fill_shader: gfx::Shader,
    fill: HashMap<FillKey, gfx::Pipeline>,
    copy_shader: gfx::Shader,
    multisampled: bool,
    copies: HashMap<CopyKey, gfx::Pipeline>,
    #[cfg(target_arch = "wasm32")]
    dynamic_copy: Option<gfx::Pipeline>,
    wide: bool,
    /// Copies take the general path: three filter taps and the gamma power, whatever their
    /// filter and gamma, to check the special cases against it.
    #[cfg(test)]
    general_copies: bool,
    crop_copy: Option<(gfx::Shader, gfx::Pipeline)>,
    field_shader: gfx::Shader,
    field: gfx::Pipeline,
    /// Made for the first field that comes in parts.
    join: Option<(gfx::Shader, gfx::Pipeline)>,
    pub(crate) presenter: Presenter<B>,
    retained: Vec<Retained<B>>,
    retained_bytes: u64,
}

impl<B: Backend> Drop for Blitter<B> {
    fn drop(&mut self) {
        let gfx = &self.gfx;
        for pipeline in self
            .fill
            .drain()
            .map(|(_, p)| p)
            .chain(self.copies.drain().map(|(_, p)| p))
        {
            gfx.release_pipeline(pipeline);
        }
        #[cfg(target_arch = "wasm32")]
        if let Some(pipeline) = self.dynamic_copy {
            gfx.release_pipeline(pipeline);
        }
        for (shader, pipeline) in self.crop_copy.into_iter().chain(self.join) {
            gfx.release_pipeline(pipeline);
            gfx.destroy_shader(shader);
        }
        gfx.release_pipeline(self.field);
        for shader in [
            self.fill_shader,
            self.colour_fill_shader,
            self.copy_shader,
            self.field_shader,
        ] {
            gfx.destroy_shader(shader);
        }
    }
}

/// The parameter words a blit takes from a uniform block of `vec4<u32>`s.
fn binding_image_and_params() -> Vec<Binding> {
    vec![
        Binding::image(0),
        Binding::new(1, BindingType::Uniform { dynamic: false }),
    ]
}

impl<B: Backend> Blitter<B> {
    pub fn new(gfx: &B, samples: u32, wide: bool) -> Self {
        use alchemii_shader::Utility;
        let shader = |kind, code: String| crate::source::utility(gfx, kind, || code);
        let colour = if samples > 1 {
            MULTISAMPLED_COLOUR
        } else {
            SINGLE_COLOUR
        };
        #[cfg(target_arch = "wasm32")]
        let copy = concat!(
            include_str!("copy-parameters.wgsl"),
            "\n",
            include_str!("copy-worker.wgsl"),
            "\n",
            include_str!("copy.wgsl")
        );
        #[cfg(not(target_arch = "wasm32"))]
        let copy = specialised_copy();
        let field_shader = shader(Utility::Field, format!("{TRIANGLE}{FIELD}"));
        Self {
            gfx: gfx.clone(),
            fill_shader: shader(Utility::Fill, format!("{TRIANGLE}{FILL}")),
            colour_fill_shader: shader(Utility::ColourFill, format!("{TRIANGLE}{COLOUR_FILL}")),
            fill: HashMap::new(),
            copy_shader: shader(
                if samples > 1 {
                    Utility::CopyMs
                } else {
                    Utility::Copy
                },
                format!("{TRIANGLE}{copy}{colour}"),
            ),
            multisampled: samples > 1,
            copies: HashMap::new(),
            #[cfg(target_arch = "wasm32")]
            dynamic_copy: None,
            wide,
            #[cfg(test)]
            general_copies: false,
            crop_copy: None,
            field: make_pipeline(
                gfx,
                PipelineKind::Blit,
                field_shader,
                binding_image_and_params(),
                Format::Rgba8,
                None,
                &[],
                1,
            ),
            field_shader,
            join: None,
            presenter: Presenter::new(gfx),
            retained: Vec::new(),
            retained_bytes: 0,
        }
    }

    fn fill_pipeline(
        &mut self,
        samples: u32,
        mask: u32,
        write: bool,
        compare: CompareFunction,
        depth_buffer: bool,
    ) -> gfx::Pipeline {
        let (gfx, fill_shader, colour_fill_shader) =
            (&self.gfx, self.fill_shader, self.colour_fill_shader);
        *self
            .fill
            .entry((mask, write, compare, samples, depth_buffer))
            .or_insert_with(|| {
                let mut desc = PipelineDesc::new(
                    PipelineKind::Fill,
                    if depth_buffer {
                        fill_shader
                    } else {
                        colour_fill_shader
                    },
                    crate::source::utility_entries::<B>().0,
                    crate::source::utility_entries::<B>().1,
                    Binding::fill(),
                );
                desc.write_mask = mask;
                desc.depth = depth_buffer.then_some(DepthState { compare, write });
                desc.samples = samples;
                gfx.create_pipeline(&desc)
            })
    }

    fn copy_pipeline(&self, constants: &[(&str, f64)]) -> gfx::Pipeline {
        make_pipeline(
            &self.gfx,
            PipelineKind::Copy,
            self.copy_shader,
            Binding::copy(self.multisampled),
            Format::Rgba8,
            None,
            constants,
            1,
        )
    }

    #[cfg(target_arch = "wasm32")]
    pub fn prepare_pipelines(&mut self, gfx: &B, samples: u32, format: Format) {
        let _ = gfx;
        self.dynamic_copy =
            Some(self.copy_pipeline(&[("dynamic_copy", 1.0), ("wide_copy", f64::from(self.wide))]));
        for mask in [0, COLOR, ALPHA, color_write::ALL] {
            self.fill_pipeline(samples, mask, true, CompareFunction::Always, true);
            if mask != 0 {
                for attached in [true, false] {
                    self.fill_pipeline(samples, mask, false, CompareFunction::Always, attached);
                }
            }
        }
        self.presenter.present_pipeline(format);
        self.presenter.weave_pipeline(format);
    }

    pub fn reset(&mut self, submission: &mut crate::Submission<B>, target: Target) {
        self.retained.clear();
        self.retained_bytes = 0;
        Self::clear_attachments(submission, target.colour, target.depth);
    }

    pub fn clear_attachments(
        submission: &mut crate::Submission<B>,
        colour: gfx::Texture,
        depth: gfx::Texture,
    ) {
        submission.list().pass(PassDesc {
            colour_start: Start::Clear,
            depth_start: Start::Clear,
            clear_depth: 0.0,
            ..PassDesc::load(colour, depth)
        });
        submission.list().end_pass();
        submission.push();
    }

    pub fn copy(
        &mut self,
        submission: &mut crate::Submission<B>,
        target: Target,
        copy: &Copy,
        pending_ram: bool,
    ) {
        self.copy_mapped(submission, target, copy, None, pending_ram);
    }

    pub fn copy_mapped(
        &mut self,
        submission: &mut crate::Submission<B>,
        target: Target,
        copy: &Copy,
        horizontal: Option<std::ops::Range<u32>>,
        pending_ram: bool,
    ) {
        let Some(range) = copy.range else { return };
        let state = &copy.state;
        let control = copy.control;
        let source_format = state.bp(0x43) & 7;
        let frame = control & (1 << 14) != 0;
        let factor = if control & (1 << 9) != 0 { 2 } else { 1 };
        let game_size = copy.retained_size();
        let frame_scale = if frame && control & (1 << 10) != 0 {
            match state.bp(0x4e) & 511 {
                0 => 256,
                n => n,
            }
        } else {
            256
        };

        let format = ((control >> 4) & 7) | (control & 8);
        let layout = if let Some((sampling, _)) = copy.texture_view() {
            let Some(fmt) = alchemii_texture::Format::from_code(sampling) else {
                return;
            };
            let (tw, _, tile_bytes) = fmt.tile();
            Layout::Texture {
                format: sampling,
                tight: game_size[0].div_ceil(tw) * tile_bytes == copy.stride,
            }
        } else {
            Layout::Frame
        };

        // Large frame vertical scale factors still use the VI's maximum field height.
        let limit = self.gfx.limit(gfx::Limit::MaxTextureSize);
        let mut size = game_size.map(|n| (n * target.scale).min(limit));
        if let Some(bounds) = &horizontal {
            size[0] = (bounds.end - bounds.start).div_ceil(factor).min(limit);
        }
        let texture = images::texture(
            &self.gfx,
            size,
            1,
            Roles::TARGET | Roles::SAMPLED | Roles::COPY_SOURCE,
        );
        let lo = state.bp(0x53);
        let hi = state.bp(0x54);
        let w = |word, shift| (word >> shift) & 63u32;
        let gamma: f32 = match control >> 7 & 3 {
            1 => 1.7,
            2 | 3 => 2.2,
            _ => 1.0,
        };
        let parameters = [
            copy.rect.x,
            copy.rect.y,
            copy.rect.width,
            copy.rect.height,
            target.scale,
            factor,
            frame_scale,
            control,
            w(lo, 0) + w(lo, 6),
            w(lo, 12) + w(lo, 18) + w(hi, 0),
            w(hi, 6) + w(hi, 12),
            gamma.recip().to_bits(),
            source_format,
            if frame { 16 } else { format },
            horizontal.as_ref().map_or(0, |bounds| bounds.start),
            horizontal
                .as_ref()
                .map_or(0, |bounds| bounds.end - bounds.start),
        ];
        let key = [
            target.scale,
            factor,
            frame_scale,
            source_format,
            parameters[13],
            control & 0x8183,
            u32::from(parameters[8] != 0 || parameters[10] != 0),
        ];
        #[cfg(test)]
        let key = if self.general_copies {
            let [scale, factor, frame_scale, source, format, control, _] = key;
            [
                scale,
                factor,
                frame_scale,
                source,
                format,
                control | 0x180,
                1,
            ]
        } else {
            key
        };
        if self.copies.len() >= MAX_COPY_PIPELINES && !self.copies.contains_key(&key) {
            for (_, pipeline) in self.copies.drain() {
                self.gfx.release_pipeline(pipeline);
            }
        }
        #[cfg(target_arch = "wasm32")]
        let dynamic = self.dynamic_copy;
        #[cfg(not(target_arch = "wasm32"))]
        let dynamic: Option<gfx::Pipeline> = None;
        let pipeline = match dynamic {
            Some(pipeline) => pipeline,
            None => match self.copies.get(&key) {
                Some(&pipeline) => pipeline,
                None => {
                    let mut constants: Vec<_> =
                        COPY_CONSTANTS.into_iter().zip(key.map(f64::from)).collect();
                    if self.wide {
                        constants.push(("wide_copy", 1.0));
                    }
                    let pipeline = self.copy_pipeline(&constants);
                    self.copies.insert(key, pipeline);
                    pipeline
                }
            },
        };
        submission.list().copy(&gfx::Copy {
            dest: texture.id,
            colour: target.colour,
            depth: target.depth,
            pipeline,
            params: parameters,
        });
        submission.push();

        let bytes = u64::from(size[0]) * u64::from(size[1]) * 4;
        self.forget_address(range.address);
        while self.retained_bytes + bytes > 64 * 1024 * 1024 {
            let Some(index) = self.retained.iter().position(|saved| !saved.pending_ram) else {
                break;
            };
            let removed = self.retained.remove(index);
            self.retained_bytes -=
                u64::from(removed.texture.width()) * u64::from(removed.texture.height()) * 4;
        }
        self.retained_bytes += bytes;
        self.retained.push(Retained {
            pending_ram,
            range,
            stride: copy.stride,
            game_size,
            layout,
            texture,
            wide_scale: horizontal.map(|_| target.scale),
        });
    }

    pub fn release_copy(&mut self, range: Range) {
        if let Some(saved) = self.retained.iter_mut().find(|saved| saved.range == range) {
            saved.pending_ram = false;
        }
    }

    pub fn forget_address(&mut self, address: u32) {
        self.retained.retain(|saved| {
            if saved.range.address != address || saved.pending_ram {
                return true;
            }
            self.retained_bytes -=
                u64::from(saved.texture.width()) * u64::from(saved.texture.height()) * 4;
            false
        });
    }

    pub fn retained_texture(&self, image: &Image) -> Option<ImageView<B>> {
        self.texture_copy(image, None)
            .map(|copy| copy.texture.view())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn samples_copy(&self, image: &Image, scale: u32) -> bool {
        self.texture_copy(image, Some(scale)).is_some()
    }

    fn texture_copy(&self, image: &Image, crop_scale: Option<u32>) -> Option<&Retained<B>> {
        let range = image.source?;
        if image.levels.len() != 1 {
            return None;
        }
        let layout = Layout::Texture {
            format: image.format,
            tight: true,
        };
        self.retained.iter().rev().find(|copy| {
            copy.range == range
                && copy.layout == layout
                && (copy.game_size == image.size
                    || crop_scale.is_some_and(|scale| {
                        copy.pending_ram
                            && alchemii_texture::Format::from_code(image.format).is_some_and(
                                |format| format.can_crop_copy(copy.game_size, image.size),
                            )
                            && [copy.texture.width(), copy.texture.height()]
                                == copy.game_size.map(|side| side * scale)
                    }))
        })
    }

    pub fn sample_texture(
        &mut self,
        submission: &mut crate::Submission<B>,
        image: &Image,
        scale: u32,
    ) -> Option<ImageView<B>> {
        if let Some(mips) = &image.retained_mips {
            let target = images::texture(
                &self.gfx,
                image.size,
                mips.len() as u32,
                Roles::COPY_DEST | Roles::SAMPLED | Roles::TARGET,
            );
            for (level, &range) in mips.iter().enumerate() {
                let copy = self
                    .retained
                    .iter()
                    .find(|copy| copy.range == range && copy.pending_ram)
                    .expect("worker mip levels stay resident until the draw");
                let size = image.size.map(|side| (side >> level).max(1));
                let scale = copy.texture.width() / size[0];
                assert_eq!(copy.game_size, size);
                assert_eq!(
                    [copy.texture.width(), copy.texture.height()],
                    size.map(|side| side * scale)
                );
                let source = copy.texture.clone();
                self.copy_guest_level(submission, source, &target, level as u32, scale);
            }
            return Some(target.view());
        }
        let copy = self.texture_copy(image, Some(scale))?;
        if copy.game_size == image.size {
            return Some(copy.texture.view());
        }
        let source = copy.texture.clone();
        let target = images::texture(
            &self.gfx,
            image.size,
            1,
            Roles::COPY_DEST | Roles::TARGET | Roles::SAMPLED,
        );
        self.copy_guest_level(submission, source, &target, 0, scale);
        Some(target.view())
    }

    fn copy_guest_level(
        &mut self,
        submission: &mut crate::Submission<B>,
        source: OwnedTexture<B>,
        target: &OwnedTexture<B>,
        level: u32,
        scale: u32,
    ) {
        if scale == 1 {
            let [width, height] = target.size().map(|side| (side >> level).max(1));
            submission
                .list()
                .copy_texture(source.id, 0, target.id, level, width, height);
            submission.push();
        } else {
            // Reproduce the centre samples used by a guest-resolution readback.
            let gfx = &self.gfx;
            let (_, pipeline) = *self.crop_copy.get_or_insert_with(|| {
                let shader = crate::source::utility(gfx, alchemii_shader::Utility::Crop, || {
                    format!("{TRIANGLE}{CROP_COPY}")
                });
                let pipeline = make_pipeline(
                    gfx,
                    PipelineKind::Blit,
                    shader,
                    binding_image_and_params(),
                    Format::Rgba8,
                    None,
                    &[],
                    1,
                );
                (shader, pipeline)
            });
            let mut blit = gfx::Blit::new(
                target.id,
                pipeline,
                &[Entry::texture(0, source.id, 0, 0), Entry::params(1)],
                &[scale, 0, 0, 0],
            );
            blit.target_mip = level;
            submission.list().blit(&blit);
            submission.push();
        }
    }

    /// Pending RAM generations in copy order, including frame copies.
    #[cfg(target_arch = "wasm32")]
    pub fn pending_copies(&self) -> impl Iterator<Item = (Range, &OwnedTexture<B>, [u32; 2])> {
        self.retained
            .iter()
            .filter(|copy| copy.pending_ram)
            .map(|copy| (copy.range, &copy.texture, copy.game_size))
    }

    pub fn retained_copy(
        &self,
        range: Range,
        include_frames: bool,
    ) -> Option<(&OwnedTexture<B>, [u32; 2])> {
        self.retained
            .iter()
            .rev()
            .find(|copy| {
                copy.range == range
                    && (include_frames || matches!(copy.layout, Layout::Texture { .. }))
            })
            .map(|copy| (&copy.texture, copy.game_size))
    }

    fn retained_field(
        &self,
        present: &Present,
        expected: Option<Range>,
    ) -> Option<(&Retained<B>, u32, u32)> {
        let size = [present.frame.width as u32, present.frame.height as u32];
        present.range.and_then(|range| {
            self.retained.iter().rev().find_map(|copy| {
                if copy.layout != Layout::Frame
                    || expected.map_or(copy.range.generation != range.generation, |key| {
                        copy.range != key
                    })
                    || copy.game_size[0] != size[0]
                    || copy.stride == 0
                {
                    return None;
                }
                let offset = range.address.checked_sub(copy.range.address)?;
                if !offset.is_multiple_of(copy.stride)
                    || !present.stride.is_multiple_of(copy.stride)
                {
                    return None;
                }
                let first = offset / copy.stride;
                let step = present.stride / copy.stride;
                let last = first + (size[1] - 1) * step;
                (step != 0 && last < copy.game_size[1]).then_some((copy, first, step))
            })
        })
    }

    pub fn complete_field(&self, present: &Present, expected: Option<Range>) -> bool {
        self.retained_field(present, expected)
            .is_some_and(|(copy, _, _)| {
                let width = present.frame.width.saturating_mul(2);
                copy.stride as usize >= width
                    && present.range.is_some_and(|field| {
                        let span = present
                            .frame
                            .height
                            .saturating_sub(1)
                            .saturating_mul(present.stride as usize)
                            .saturating_add(width);
                        span <= field.bytes
                            && (field.address - copy.range.address) as usize + span
                                <= copy.range.bytes
                    })
            })
    }

    pub fn retained_bytes(&self) -> u64 {
        self.retained_bytes
    }

    pub fn field(
        &self,
        submission: &mut crate::Submission<B>,
        present: &Present,
        expected: Option<Range>,
    ) -> Option<(OwnedTexture<B>, Range)> {
        let size = [present.frame.width as u32, present.frame.height as u32];
        let (copy, first, step) = self.retained_field(present, expected)?;
        let texture = {
            let scale = copy
                .wide_scale
                .unwrap_or_else(|| copy.texture.width() / copy.game_size[0]);
            if first == 0 && step == 1 && size == copy.game_size {
                Some(copy.texture.clone())
            } else if (first + (size[1] - 1) * step + 1) * scale <= copy.texture.height() {
                let texture = images::texture(
                    &self.gfx,
                    [
                        copy.wide_scale
                            .map_or(size[0] * scale, |_| copy.texture.width()),
                        size[1] * scale,
                    ],
                    1,
                    Roles::TARGET | Roles::SAMPLED | Roles::COPY_SOURCE,
                );
                submission.list().blit(&gfx::Blit::new(
                    texture.id,
                    self.field,
                    &[Entry::texture(0, copy.texture.id, 0, 0), Entry::params(1)],
                    &[first, step, scale, 0],
                ));
                submission.push();
                Some(texture)
            } else {
                None
            }
        }?;
        Some((texture, copy.range))
    }

    /// Draws the lines of `upper` and, below them, those of `lower` into `target`.
    fn join(
        &mut self,
        submission: &mut crate::Submission<B>,
        target: &OwnedTexture<B>,
        scale: u32,
        [upper, lower]: [&Rows<B>; 2],
    ) {
        let (_, pipeline) = *self.join.get_or_insert_with(|| {
            let gfx = &self.gfx;
            let shader = crate::source::utility(gfx, alchemii_shader::Utility::Join, || {
                format!("{TRIANGLE}{JOIN}")
            });
            let mut bindings = binding_image_and_params();
            bindings.push(Binding::image(2));
            let pipeline = make_pipeline(
                gfx,
                PipelineKind::Blit,
                shader,
                bindings,
                Format::Rgba8,
                None,
                &[],
                1,
            );
            (shader, pipeline)
        });
        submission.list().blit(&gfx::Blit::new(
            target.id,
            pipeline,
            &[
                Entry::texture(0, upper.texture.id, 0, 0),
                Entry::params(1),
                Entry::texture(2, lower.texture.id, 0, 0),
            ],
            &[
                upper.first,
                upper.step,
                scale,
                upper.lines,
                lower.first,
                lower.step,
                0,
                0,
            ],
        ));
        submission.push();
    }

    /// The field put together from the copies its lines come from, at their scale. `None` when
    /// one is gone.
    pub fn joined_field(
        &mut self,
        submission: &mut crate::Submission<B>,
        present: &Present,
    ) -> Option<OwnedTexture<B>> {
        let width = present.frame.width as u32;
        let mut scale = 0;
        let rows = present.bands.iter().map(|band| {
            let copy = self.retained.iter().rev().find(|copy| {
                copy.range == band.copy
                    && copy.layout == Layout::Frame
                    && copy.game_size[0] == width
                    && copy.wide_scale.is_none()
            })?;
            let size = [copy.texture.width(), copy.texture.height()];
            if scale == 0 {
                scale = size[0] / width;
            }
            let last = band.first + (band.lines - 1) * band.step;
            (size[0] == width * scale && last < copy.game_size[1] && (last + 1) * scale <= size[1])
                .then(|| Rows {
                    texture: copy.texture.clone(),
                    first: band.first,
                    step: band.step,
                    lines: band.lines,
                })
        });
        let mut parts = rows.collect::<Option<Vec<_>>>()?.into_iter();
        let mut joined = parts.next()?;
        let mut rest = parts.next();
        loop {
            // A lone copy is drawn as if it were its own lower part, which has no line.
            let lower = rest.take();
            let lines = joined.lines + lower.as_ref().map_or(0, |rows| rows.lines);
            let texture = images::texture(
                &self.gfx,
                [width * scale, lines * scale],
                1,
                Roles::TARGET | Roles::SAMPLED | Roles::COPY_SOURCE,
            );
            self.join(
                submission,
                &texture,
                scale,
                [&joined, lower.as_ref().unwrap_or(&joined)],
            );
            joined = Rows {
                texture,
                first: 0,
                step: 1,
                lines,
            };
            rest = parts.next();
            if rest.is_none() {
                return Some(joined.texture);
            }
        }
    }

    pub fn picture(&self, present: Present, retained: Option<OwnedTexture<B>>) -> Picture<B> {
        let size = [present.frame.width as u32, present.frame.height as u32];
        let mut frame = present.frame;
        let texture = retained.unwrap_or_else(|| {
            if let Some(yuyv) = present.yuyv {
                frame.rgb = alchemii_render::decode_yuyv(
                    &yuyv,
                    frame.width,
                    frame.height,
                    present.stride as usize,
                )
                .expect("deferred VI field contains its full YUYV span");
            }
            frame_texture(&self.gfx, &frame, size)
        });
        Picture {
            frame,
            texture,
            presentation: None,
            #[cfg(feature = "record-ops")]
            record_id: 0,
        }
    }

    pub fn present(
        &mut self,
        submission: &mut crate::Submission<B>,
        source: &OwnedTexture<B>,
        target: gfx::Texture,
        format: Format,
        viewport: [f32; 4],
    ) {
        self.presenter
            .encode(submission.list(), source, target, format, viewport);
        submission.push();
    }

    /// The fill that clears `clear.rect` (in guest pixels), for [`Fill::draw`].
    pub fn clear(
        &mut self,
        samples: u32,
        scale: u32,
        clear: Clear,
        compare: CompareFunction,
    ) -> Option<Fill> {
        let Rect {
            x,
            y,
            width,
            height,
        } = clear.rect;
        let width = width.min(WIDTH.saturating_sub(x));
        let height = height.min(HEIGHT.saturating_sub(y));
        let s = scale;
        self.fill(
            samples,
            clear,
            compare,
            [x * s, y * s, width * s, height * s],
        )
    }

    /// The fill that clears `[x, y, width, height]` in EFB pixels: one full-target triangle
    /// cut to that rectangle, writing the clear's colour and depth through the masks it
    /// enables. `None` when it would write nothing.
    pub fn fill(
        &mut self,
        samples: u32,
        clear: Clear,
        compare: CompareFunction,
        [x, y, width, height]: [u32; 4],
    ) -> Option<Fill> {
        if width == 0 || height == 0 {
            return None;
        }
        let mut mask = 0;
        let mut depth = clear.depth;
        if clear.format == 3 {
            if clear.colour_mask && depth.is_none() {
                let [r, g, b, _] = clear.colour;
                depth = Some(u32::from_be_bytes([0, r, g, b]));
            }
        } else {
            if clear.colour_mask {
                mask |= COLOR;
            }
            if clear.alpha_mask {
                mask |= ALPHA;
            }
        }
        if mask == 0 && depth.is_none() {
            return None;
        }
        let mut pipeline =
            |attached| self.fill_pipeline(samples, mask, depth.is_some(), compare, attached);
        let depthless =
            (depth.is_none() && compare == CompareFunction::Always).then(|| pipeline(false));
        let pipeline = pipeline(true);
        let colour = clear.colour.map(|n| (f32::from(n) / 255.0).to_bits());
        Some(Fill {
            pipeline,
            depthless,
            depth: DepthState {
                compare,
                write: depth.is_some(),
            },
            writes_colour: mask != 0,
            writes_depth: depth.is_some(),
            params: [
                colour[0],
                colour[1],
                colour[2],
                colour[3],
                (depth.unwrap_or(0) as f32 / 16_777_215.0).to_bits(),
                0,
                0,
                0,
            ],
            rect: [x, y, width, height],
        })
    }

    /// The fill for a direct EFB write (a poke) of one pixel.
    pub fn write(
        &mut self,
        samples: u32,
        scale: u32,
        format: u32,
        write: crate::EfbWrite,
    ) -> Option<Fill> {
        let crate::EfbWrite { pe, address, value } = write;
        let depth = address & (1 << 22) != 0;
        let mut rgba = value.rotate_left(8).to_be_bytes();
        if pe[2] & 0x100 != 0 {
            rgba[3] = pe[2] as u8;
        }
        self.clear(
            samples,
            scale,
            Clear {
                rect: Rect {
                    x: address >> 2 & 1023,
                    y: address >> 12 & 1023,
                    width: 1,
                    height: 1,
                },
                colour: quantize(rgba, format),
                colour_mask: !depth && pe[1] & 8 != 0,
                alpha_mask: !depth && pe[1] & 16 != 0,
                depth: (depth && pe[0] & 0x11 == 0x11).then_some({
                    if format == 2 {
                        value & 0xffff00
                    } else {
                        value & 0xffffff
                    }
                }),
                format,
            },
            if depth {
                pipeline::compare(u32::from(pe[0]))
            } else {
                CompareFunction::Always
            },
        )
    }
}

/// A clear or direct EFB write, drawn into the EFB's render pass in its place among the batch's
/// draws ([`crate::Renderer`] keeps them in order), so it needs no render pass of its own.
pub struct Fill {
    pipeline: gfx::Pipeline,
    /// The pipeline for a render pass without the depth buffer, when the fill neither tests
    /// nor writes depth.
    depthless: Option<gfx::Pipeline>,
    depth: DepthState,
    writes_colour: bool,
    writes_depth: bool,
    params: [u32; 8],
    rect: [u32; 4],
}

impl Fill {
    /// Whether the fill leaves alone what an EFB copy reads: the depth when `depth` is set and
    /// the colour otherwise, within `[x, y, width, height]` in EFB pixels.
    pub fn spares(&self, depth: bool, [x, y, width, height]: [u32; 4]) -> bool {
        let [fx, fy, fwidth, fheight] = self.rect;
        !(if depth {
            self.writes_depth
        } else {
            self.writes_colour
        }) || fx >= x + width
            || x >= fx + fwidth
            || fy >= y + height
            || y >= fy + fheight
    }

    pub fn rect(&self) -> gfx::Rect {
        let [x, y, width, height] = self.rect;
        gfx::Rect {
            x,
            y,
            width,
            height,
        }
    }

    /// Whether the fill tests or writes depth, so its render pass needs the depth buffer.
    pub fn uses_depth(&self) -> bool {
        self.depthless.is_none()
    }

    /// Draws the fill in a render pass with the depth buffer or, when `depth_buffer` is false
    /// (only for a fill that does not [use depth](Self::uses_depth)), without it. It leaves its
    /// own pipeline, bindings and scissor set.
    pub fn draw(&self, list: &mut List, depth_buffer: bool) {
        let [x, y, width, height] = self.rect;
        let pipeline = match self.depthless {
            Some(depthless) if !depth_buffer => depthless,
            _ => self.pipeline,
        };
        list.fill(gfx::Fill {
            rect: gfx::Rect {
                x,
                y,
                width,
                height,
            },
            pipeline,
            depth: self.depth,
            params: self.params,
        });
    }
}

pub fn quantize([r, g, b, a]: [u8; 4], format: u32) -> [u8; 4] {
    let five = |v: u8| (v & 248) | (v >> 5);
    let six = |v: u8| (v & 252) | (v >> 6);
    match format {
        1 => [r, g, b, a].map(six),
        2 => [five(r), six(g), five(b), 255],
        _ => [r, g, b, 255],
    }
}

fn frame_texture<B: Backend>(
    gfx: &B,
    frame: &alchemii_render::Frame,
    size: [u32; 2],
) -> OwnedTexture<B> {
    let texture = images::texture(
        gfx,
        size,
        1,
        Roles::COPY_DEST | Roles::SAMPLED | Roles::COPY_SOURCE,
    );
    // Expand straight into the upload: no RGBA copy of the field on the side.
    images::upload_levels(gfx, &texture, &[(0, size)], |_, texels| {
        let texels = texels.as_chunks_mut::<4>().0;
        if frame.rgb.is_empty() {
            // A field only its retained copy has, which is gone: black.
            texels.fill([0, 0, 0, 255]);
        } else {
            let rgb = frame.rgb.as_chunks::<3>().0;
            assert_eq!(rgb.len(), texels.len(), "a field's pixels fill its texture");
            for (texel, &[r, g, b]) in texels.iter_mut().zip(rgb) {
                *texel = [r, g, b, 255];
            }
        }
    });
    texture
}

/// Composites a ready picture into a host target without owning any guest rendering state.
pub struct Presenter<B: Backend> {
    gfx: B,
    presentation: gfx::Shader,
    weave_shader: gfx::Shader,
    present: HashMap<Format, gfx::Pipeline>,
    weave: HashMap<Format, gfx::Pipeline>,
    /// The desktop interface drawn over the picture, made on first use.
    overlay: Option<(gfx::Shader, HashMap<Format, gfx::Pipeline>)>,
    sampler: gfx::Sampler,
    filter: Option<alchemii_render::display::Options>,
    filtered: HashMap<alchemii_shader::Utility, (gfx::Shader, HashMap<Format, gfx::Pipeline>)>,
    assembled: Option<OwnedTexture<B>>,
    spatial_cells: Option<OwnedTexture<B>>,
    /// The enlarged picture FSR 1.0 sharpens, at the size of its place in the target.
    enlarged: Option<OwnedTexture<B>>,
    /// Spatial is FSR 1.0 rather than the browser's shader (spec 04c section 5).
    fsr1: bool,
    /// For 1:1 blits, where some GPUs (V3D) mix a little of a neighbour into a linear sample
    /// even at a texel centre.
    nearest: gfx::Sampler,
}

impl<B: Backend> Drop for Presenter<B> {
    fn drop(&mut self) {
        let gfx = &self.gfx;
        for (_, pipeline) in self.present.drain().chain(self.weave.drain()) {
            gfx.release_pipeline(pipeline);
        }
        if let Some((shader, mut pipelines)) = self.overlay.take() {
            for (_, pipeline) in pipelines.drain() {
                gfx.release_pipeline(pipeline);
            }
            gfx.destroy_shader(shader);
        }
        for (_, (shader, pipelines)) in self.filtered.drain() {
            for (_, pipeline) in pipelines {
                gfx.release_pipeline(pipeline);
            }
            gfx.destroy_shader(shader);
        }
        gfx.release_sampler(self.sampler);
        gfx.release_sampler(self.nearest);
        gfx.destroy_shader(self.presentation);
        gfx.destroy_shader(self.weave_shader);
    }
}

/// Whether `viewport` shows a `size` picture 1:1 at a whole-pixel offset, so every target pixel
/// centre lands on a texel centre and nearest sampling reads exactly what linear would ideally.
fn one_to_one([width, height]: [u32; 2], [x, y, w, h]: [f32; 4]) -> bool {
    x.fract() == 0. && y.fract() == 0. && w == width as f32 && h == height as f32
}

impl<B: Backend> Presenter<B> {
    pub fn new(gfx: &B) -> Self {
        Self {
            gfx: gfx.clone(),
            presentation: crate::source::utility(gfx, alchemii_shader::Utility::Present, || {
                PRESENT.to_owned()
            }),
            weave_shader: crate::source::utility(gfx, alchemii_shader::Utility::Weave, || {
                WEAVE.to_owned()
            }),
            present: HashMap::new(),
            weave: HashMap::new(),
            overlay: None,
            filter: None,
            filtered: HashMap::new(),
            assembled: None,
            spatial_cells: None,
            enlarged: None,
            fsr1: B::KIND.language == gfx::Language::Spirv,
            sampler: gfx.create_sampler(&SamplerDesc {
                mag: FilterMode::Linear,
                min: FilterMode::Linear,
                ..SamplerDesc::default()
            }),
            nearest: gfx.create_sampler(&SamplerDesc::default()),
        }
    }

    /// Enables final-picture filtering for the host display. Recorded replay and
    /// picture reads keep using their original, upstream paths.
    pub fn set_filter(&mut self, options: alchemii_render::display::Options) {
        self.filter = Some(options);
        if options.filter != alchemii_render::display::Filter::Spatial || options.sharpness <= 0.0 {
            self.enlarged = None;
        }
    }

    /// Runs the browser's Spatial shader on any back end, so native tests can check and time it.
    #[doc(hidden)]
    pub fn use_browser_spatial(&mut self, on: bool) {
        self.fsr1 = !on && B::KIND.language == gfx::Language::Spirv;
    }

    fn filter_pipeline(&mut self, kind: alchemii_shader::Utility, format: Format) -> gfx::Pipeline {
        let gfx = &self.gfx;
        let (shader, pipelines) = self.filtered.entry(kind).or_insert_with(|| {
            let shader = crate::source::utility(gfx, kind, || alchemii_shader::utility_wgsl(kind));
            (shader, HashMap::new())
        });
        *pipelines.entry(format).or_insert_with(|| {
            let mut bindings = vec![Binding::image(0)];
            if kind != alchemii_shader::Utility::DisplayFlat {
                bindings.extend([
                    Binding::new(1, BindingType::Sampler),
                    Binding::new(2, BindingType::Uniform { dynamic: false }),
                ]);
            }
            make_pipeline(
                gfx,
                PipelineKind::Blit,
                *shader,
                bindings,
                format,
                None,
                &[],
                1,
            )
        })
    }

    fn present_pipeline(&mut self, format: Format) -> gfx::Pipeline {
        let (gfx, shader) = (&self.gfx, self.presentation);
        *self.present.entry(format).or_insert_with(|| {
            make_pipeline(
                gfx,
                PipelineKind::Blit,
                shader,
                vec![Binding::image(0), Binding::new(1, BindingType::Sampler)],
                format,
                None,
                &[("srgb", 0.0)],
                1,
            )
        })
    }

    fn weave_pipeline(&mut self, format: Format) -> gfx::Pipeline {
        let (gfx, shader) = (&self.gfx, self.weave_shader);
        *self.weave.entry(format).or_insert_with(|| {
            make_pipeline(
                gfx,
                PipelineKind::Blit,
                shader,
                vec![
                    Binding::image(0),
                    Binding::new(1, BindingType::Sampler),
                    Binding::image(2),
                ],
                format,
                None,
                &[("srgb", 0.0)],
                1,
            )
        })
    }

    /// The premultiplied interface over the whole target (`zig/gpu/blit.zig` `overlayPipeline`).
    fn overlay_pipeline(&mut self, format: Format) -> gfx::Pipeline {
        let gfx = &self.gfx;
        let (shader, pipelines) = self.overlay.get_or_insert_with(|| {
            let shader = crate::source::utility(gfx, alchemii_shader::Utility::Overlay, || {
                alchemii_shader::utility_wgsl(alchemii_shader::Utility::Overlay)
            });
            (shader, HashMap::new())
        });
        *pipelines.entry(format).or_insert_with(|| {
            let (vertex, fragment) = crate::source::utility_entries::<B>();
            let mut desc = PipelineDesc::new(
                PipelineKind::Blit,
                *shader,
                vertex,
                fragment,
                vec![Binding::image(0), Binding::new(1, BindingType::Sampler)],
            );
            desc.format = format;
            let over = gfx::BlendComponent {
                src_factor: gfx::BlendFactor::One,
                dst_factor: gfx::BlendFactor::OneMinusSrcAlpha,
                operation: gfx::BlendOperation::Add,
            };
            desc.blend = Some(gfx::BlendState {
                color: over,
                alpha: over,
            });
            gfx.create_pipeline(&desc)
        })
    }

    /// Draws `picture` into `target` at `viewport` and submits it.
    pub fn present_in(
        &mut self,
        picture: &Picture<B>,
        target: gfx::Texture,
        format: Format,
        viewport: [f32; 4],
    ) {
        let mut list = List::new();
        self.encode(&mut list, &picture.texture, target, format, viewport);
        self.gfx.submit(&list);
    }

    /// Draws the host picture into the desktop viewport, including any black bars, and submits
    /// it.
    pub fn present_display_in(
        &mut self,
        picture: &crate::DisplayPicture<B>,
        target: gfx::Texture,
        format: Format,
        viewport: [f32; 4],
    ) -> gfx::Serial {
        self.present_display_over(picture, target, format, viewport, None)
    }

    /// As [`Self::present_display_in`], with `overlay` (premultiplied RGBA, the target's
    /// size) drawn over the whole target in the same submission. Native presenters only.
    pub fn present_display_over(
        &mut self,
        picture: &crate::DisplayPicture<B>,
        target: gfx::Texture,
        format: Format,
        viewport: [f32; 4],
        overlay: Option<gfx::Texture>,
    ) -> gfx::Serial {
        let mut list = List::new();
        self.display(&mut list, picture, target, format, viewport);
        list.overlay = overlay.map(|texture| gfx::Overlay {
            texture,
            pipeline: self.overlay_pipeline(format),
        });
        self.gfx.submit(&list)
    }

    /// Draws `interface` (premultiplied and opaque, the target's `size`) 1:1 over the whole
    /// target and submits it: a window that shows only the GUI.
    pub fn present_interface(
        &mut self,
        interface: gfx::Texture,
        target: gfx::Texture,
        format: Format,
        [width, height]: [u32; 2],
    ) {
        let mut list = List::new();
        list.present(&gfx::Present {
            target,
            pipeline: self.overlay_pipeline(format),
            sampler: self.nearest,
            viewport: [0.0, 0.0, width as f32, height as f32],
            top: interface,
            bottom: gfx::Texture::NONE,
            params: None,
        });
        self.gfx.submit(&list);
    }

    pub(crate) fn display(
        &mut self,
        list: &mut List,
        picture: &crate::DisplayPicture<B>,
        target: gfx::Texture,
        format: Format,
        viewport: [f32; 4],
    ) {
        if let Some(options) = self.filter {
            self.filtered_display(list, picture, target, format, viewport, options);
        } else if let Some(bottom) = &picture.bottom {
            self.weave(list, [&picture.top, bottom], target, format, viewport);
        } else {
            self.encode(list, &picture.top, target, format, viewport);
        }
    }

    fn filtered_display(
        &mut self,
        list: &mut List,
        picture: &crate::DisplayPicture<B>,
        target: gfx::Texture,
        format: Format,
        viewport: [f32; 4],
        options: alchemii_render::display::Options,
    ) {
        use alchemii_render::display::Filter;
        use alchemii_shader::Utility;

        let size = picture.size().map(|v| v as u32);
        let [_, _, w, h] = viewport;
        if one_to_one(size, viewport) {
            if let Some(bottom) = &picture.bottom {
                self.weave(list, [&picture.top, bottom], target, format, viewport);
            } else {
                self.encode(list, &picture.top, target, format, viewport);
            }
            return;
        }
        let source = if let Some(bottom) = &picture.bottom {
            let pipeline = self.weave_pipeline(Format::Rgba8);
            if self
                .assembled
                .as_ref()
                .is_none_or(|image| image.size() != size)
            {
                self.assembled = Some(images::texture(
                    &self.gfx,
                    size,
                    1,
                    Roles::TARGET | Roles::SAMPLED,
                ));
            }
            let assembled = self
                .assembled
                .as_ref()
                .expect("woven picture target")
                .clone();
            list.blit(&gfx::Blit::new(
                assembled.id,
                pipeline,
                &[
                    Entry::texture(0, picture.top.id, 0, 0),
                    Entry::sampler(1, self.nearest),
                    Entry::texture(2, bottom.id, 0, 0),
                ],
                &[],
            ));
            assembled
        } else {
            picture.top.clone()
        };

        // On Metal, Spatial is Apple's MetalFX spatial upscaler, run by the presenter: the
        // list draws Sharp bilinear and asks for MetalFX in the parameters' fourth word.
        let metalfx = options.filter == Filter::Spatial && B::KIND.language == gfx::Language::Msl;
        let filter = if metalfx {
            Filter::SharpBilinear
        } else {
            options.filter
        };
        if self.fsr1 && filter == Filter::Spatial && w >= size[0] as f32 && h >= size[1] as f32 {
            self.fsr1(list, &source, target, format, viewport, options.sharpness);
            return;
        }
        let prepare = filter == Filter::Spatial
            && B::KIND.language == gfx::Language::Wgsl
            && w >= 2.0 * size[0] as f32
            && h >= 2.0 * size[1] as f32;
        let kind = match filter {
            Filter::Spatial if prepare => Utility::DisplaySpatialPrepared,
            Filter::Nearest => Utility::DisplayNearest,
            Filter::SharpBilinear
                if (w as u32).is_multiple_of(size[0]) && (h as u32).is_multiple_of(size[1]) =>
            {
                Utility::DisplayNearest
            }
            Filter::SharpBilinear => Utility::DisplaySharp,
            Filter::Spatial if w >= size[0] as f32 && h >= size[1] as f32 => {
                Utility::DisplaySpatial
            }
            Filter::Spatial | Filter::Bilinear => {
                self.encode(list, &source, target, format, viewport);
                return;
            }
        };
        let source = if prepare {
            let prepass = self.filter_pipeline(Utility::DisplayFlat, Format::Rgba8);
            if self
                .spatial_cells
                .as_ref()
                .is_none_or(|image| image.size() != size)
            {
                self.spatial_cells = Some(images::texture(
                    &self.gfx,
                    size,
                    1,
                    Roles::TARGET | Roles::SAMPLED,
                ));
            }
            let cells = self.spatial_cells.as_ref().expect("Spatial input target");
            list.blit(&gfx::Blit::new(
                cells.id,
                prepass,
                &[Entry::texture(0, source.id, 0, 0)],
                &[],
            ));
            cells.id
        } else {
            source.id
        };
        let pipeline = self.filter_pipeline(kind, format);
        let sampler = if kind == Utility::DisplayNearest {
            self.nearest
        } else {
            self.sampler
        };
        list.present(&gfx::Present {
            target,
            pipeline,
            sampler,
            viewport,
            top: source,
            bottom: gfx::Texture::NONE,
            params: Some(
                [w, h, options.sharpness, if metalfx { 1.0 } else { 0.0 }].map(f32::to_bits),
            ),
        });
    }

    /// AMD FSR 1.0: EASU enlarges `source` to the viewport, then RCAS sharpens that. With no
    /// sharpening EASU draws straight into the target.
    fn fsr1(
        &mut self,
        list: &mut List,
        source: &OwnedTexture<B>,
        target: gfx::Texture,
        format: Format,
        viewport: [f32; 4],
        sharpness: f32,
    ) {
        use alchemii_shader::Utility;

        let [_, _, w, h] = viewport;
        let params = [w, h, sharpness, 0.0].map(f32::to_bits);
        let mut top = source.id;
        let mut last = Utility::DisplayEasu;
        if sharpness > 0.0 {
            let size = [w, h].map(|v| v.ceil() as u32);
            if self.enlarged.as_ref().is_none_or(|i| i.size() != size) {
                self.enlarged = Some(images::texture(
                    &self.gfx,
                    size,
                    1,
                    Roles::TARGET | Roles::SAMPLED,
                ));
            }
            let enlarged = self.enlarged.as_ref().expect("enlarged picture").id;
            let easu = self.filter_pipeline(Utility::DisplayEasu, Format::Rgba8);
            list.blit(&gfx::Blit::new(
                enlarged,
                easu,
                &[
                    Entry::texture(0, source.id, 0, 0),
                    Entry::sampler(1, self.sampler),
                    Entry::params(2),
                ],
                &params,
            ));
            top = enlarged;
            last = Utility::DisplayRcas;
        }
        list.present(&gfx::Present {
            target,
            pipeline: self.filter_pipeline(last, format),
            sampler: self.sampler,
            viewport,
            top,
            bottom: gfx::Texture::NONE,
            params: Some(params),
        });
    }

    fn weave(
        &mut self,
        list: &mut List,
        [top, bottom]: [&OwnedTexture<B>; 2],
        target: gfx::Texture,
        format: Format,
        viewport: [f32; 4],
    ) {
        let pipeline = self.weave_pipeline(format);
        // The woven picture is twice a field's height.
        let sampler = if one_to_one([top.width(), 2 * top.height()], viewport) {
            self.nearest
        } else {
            self.sampler
        };
        list.present(&gfx::Present {
            target,
            pipeline,
            sampler,
            viewport,
            top: top.id,
            bottom: bottom.id,
            params: None,
        });
    }

    fn encode(
        &mut self,
        list: &mut List,
        source: &OwnedTexture<B>,
        target: gfx::Texture,
        format: Format,
        viewport: [f32; 4],
    ) {
        let pipeline = self.present_pipeline(format);
        let sampler = if one_to_one(source.size(), viewport) {
            self.nearest
        } else {
            self.sampler
        };
        list.present(&gfx::Present {
            target,
            pipeline,
            sampler,
            viewport,
            top: source.id,
            bottom: gfx::Texture::NONE,
            params: None,
        });
    }
}

/// A full-target triangle pipeline (entry points `vertex` and `fragment`) with explicit
/// bindings and the fragment stage's overridable `constants`.
#[allow(clippy::too_many_arguments)]
fn make_pipeline<B: Backend>(
    gfx: &B,
    kind: PipelineKind,
    shader: gfx::Shader,
    bindings: Vec<Binding>,
    format: Format,
    depth: Option<DepthState>,
    constants: &[(&str, f64)],
    samples: u32,
) -> gfx::Pipeline {
    let (vertex, fragment) = crate::source::utility_entries::<B>();
    let mut desc = PipelineDesc::new(kind, shader, vertex, fragment, bindings);
    desc.format = format;
    desc.depth = depth;
    desc.samples = samples;
    desc.constants = constants
        .iter()
        .map(|&(name, value)| (name.to_owned(), value))
        .collect();
    gfx.create_pipeline(&desc)
}

#[cfg(test)]
mod tests {
    use alchemii_render::{Clear, Command, Copy, Range, Rect};

    use super::one_to_one;
    use crate::{Options, fast_tests::state, gpu_test};

    type Renderer = crate::Renderer<gpu_test::Gfx>;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn native_copies_use_only_specialised_parameters() {
        let shader = super::specialised_copy();
        for dynamic in [
            "current_",
            "dynamic_copy",
            "p.geometry",
            "p.formats.x",
            "p.formats.y",
        ] {
            assert!(!shader.contains(dynamic), "{dynamic}");
        }
        for name in super::COPY_CONSTANTS {
            assert!(shader.contains(name), "{name}");
        }
    }

    /// Only a whole-pixel 1:1 blit samples nearest; bars keep it, and scaling or a half-pixel
    /// offset keep linear filtering.
    #[test]
    fn presentation_samples_nearest_only_one_to_one() {
        let size = [608, 453];
        assert!(one_to_one(size, [0., 0., 608., 453.]));
        assert!(one_to_one(size, [16., 3., 608., 453.]));
        assert!(!one_to_one(size, [0.5, 0., 608., 453.]));
        assert!(!one_to_one(size, [16., 2.5, 608., 453.]));
        assert!(!one_to_one(size, [0., 0., 1216., 906.]));
        assert!(!one_to_one(size, [0., 0., 607., 453.]));
        assert!(!one_to_one(size, [0., 0., 608., 453.5]));
    }

    /// Copies whose vertical filter weighs only the middle row read one EFB pixel instead of
    /// three, and copies without gamma skip its power: the same pixels as the general path.
    #[test]
    fn one_tap_and_gammaless_copies_match_the_general_path() {
        let Some(gfx) = gpu_test::gfx() else {
            println!("copy path GPU test skipped: no GPU device");
            return;
        };
        let (width, height) = (16, 8);
        let mut seed = 0x9e37_79b9_u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let pixels: Vec<[u8; 4]> = (0..width * height).map(|_| next().to_le_bytes()).collect();
        let mut checked = 0;
        for source_format in [0, 1, 2] {
            for middle in [64, 40, 21, 100] {
                let (lo, hi) = (((middle / 2) << 12) | ((middle - middle / 2) << 18), 0);
                let copy_state = state(
                    &[],
                    &[],
                    &[
                        (0x43, source_format),
                        (0x53, lo),
                        (0x54, hi),
                        (0x21, ((width - 1) << 12) | (height - 1)),
                    ],
                );
                let render = |general: bool| {
                    let mut renderer = Renderer::new(
                        gfx.clone(),
                        Options {
                            scale: 1,
                            efb_readbacks: true,
                        },
                    )
                    .unwrap();
                    renderer.blit.general_copies = general;
                    for (i, &colour) in pixels.iter().enumerate() {
                        let i = i as u32;
                        renderer.push(Command::Clear(Clear {
                            rect: Rect {
                                x: i % width,
                                y: i / width,
                                width: 1,
                                height: 1,
                            },
                            colour,
                            colour_mask: true,
                            alpha_mask: true,
                            depth: None,
                            format: source_format,
                        }));
                    }
                    let mut results = Vec::new();
                    for format in 0..16 {
                        // Clamping, half size and RGB to YUV, but no gamma.
                        for extra in [0, 3, 1 << 9, 1 << 15] {
                            let control = ((format & 7) << 4) | (format & 8) | extra;
                            let range = Range {
                                address: 0x10_0000 * (1 + results.len() as u32),
                                bytes: 2048,
                                generation: 1,
                            };
                            renderer.push(Command::Copy(Box::new(Copy {
                                pending_ram: true,
                                state: copy_state.clone(),
                                control,
                                rect: Rect {
                                    x: 2,
                                    y: 2,
                                    width: 8,
                                    height: 4,
                                },
                                destination: range.address,
                                stride: 256,
                                range: Some(range),
                            })));
                            results.push((
                                control,
                                renderer.read_copy_wait(range).map(|pixels| pixels.rgba),
                            ));
                        }
                    }
                    // The special cases are in use unless the general path is forced.
                    assert!(renderer.blit.copies.keys().all(|key| {
                        let special = key[5] & 0x180 == 0 && key[6] == 0;
                        special != general
                    }));
                    results
                };
                let (special, general) = (render(false), render(true));
                for ((control, special), (_, general)) in special.iter().zip(&general) {
                    assert_eq!(
                        special, general,
                        "source format {source_format}, middle weight {middle}, control {control:#x}"
                    );
                    checked += usize::from(special.is_some());
                }
            }
        }
        assert!(checked > 0);
    }
}
