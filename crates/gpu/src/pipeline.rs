use alchemii_gfx::{
    Backend, BlendComponent, BlendFactor, BlendOperation, BlendState, CompareFunction, DepthState,
    PipelineDesc, PipelineKind, Shader, VertexLayout, color_write,
};
use alchemii_render::Draw;
use alchemii_shader::{EfbOutput, Key, VertexInputs, writes_frag_depth};

use crate::formats::bitwise_logic;
use crate::geometry;
use crate::images::Sampling;

/// Colour write masks: the colour channels, alpha, all and none.
const COLOR: u32 = color_write::R | color_write::G | color_write::B;
const ALPHA: u32 = color_write::A;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Pipeline {
    key: Key,
    output: EfbOutput,
    anisotropy: (u8, u8),
    compare: CompareFunction,
    depth_write: bool,
    blend: Option<BlendState>,
    mask: u32,
    /// The values in the draw's CPU-path vertices: what every pipeline of its plan reads.
    inputs: VertexInputs,
}

/// State WebGPU must know when it creates the render pipeline. All CPU
/// fallback draws use the same full layout, including the depth-only pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Fixed {
    compare: CompareFunction,
    depth_write: bool,
    blend: Option<BlendState>,
    mask: u32,
    fragment: &'static str,
    depth_buffer: bool,
}

/// One of a plan's pipelines, in their order in [`Plan::compiled`].
#[derive(Clone, Copy)]
pub(crate) enum Pass {
    Main,
    Alpha,
    Early,
}

pub struct Plan {
    pub general: bool,
    /// The render pipelines with the depth buffer, by [`Pass`], where already looked up.
    pub compiled: [Option<alchemii_gfx::Pipeline>; 3],
    pub main: Pipeline,
    pub alpha: Option<Pipeline>,
    pub early: Option<Pipeline>,
    /// The draw combines source and destination bits ([`bitwise_logic`]), exactly or not.
    pub bitwise_logic: bool,
    pub approximated_logic: bool,
    /// The vertex layout all three pipelines draw from.
    pub layout: geometry::Layout,
}

/// How a draw's bitwise logic operation is carried out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Logic {
    /// The back end applies the operation to the pixels' bits; else blending approximates it.
    pub exact: bool,
    /// The pixels hold the EFB's other 24-bit format than the draw's ([`crate::formats`]).
    pub repack: bool,
}

// Commands carry register snapshots, so equality detects state changes even in replayed streams.
pub struct DrawState {
    bp: [u32; 256],
    bp_version: u64,
    numtex: u32,
    colours: [[i32; 4]; 4],
    constants: [[u8; 4]; 4],
    images: [Option<(u64, [u32; 2])>; 8],
}

impl Default for DrawState {
    fn default() -> Self {
        Self {
            bp: [0; 256],
            bp_version: 0,
            numtex: 0,
            colours: [[0; 4]; 4],
            constants: [[0; 4]; 4],
            images: [None; 8],
        }
    }
}

impl DrawState {
    pub fn update(&mut self, draw: &Draw) {
        self.bp.copy_from_slice(draw.state.bp_words());
        self.bp_version = draw.state.bank_versions()[6];
        self.numtex = draw.state.xf(0x103f);
        self.colours = draw.colours;
        self.constants = draw.constants;
        self.images = draw
            .images
            .each_ref()
            .map(|image| image.as_ref().map(|image| (image.id, image.size)));
    }

    pub fn matches(&self, draw: &Draw) -> bool {
        // Other XF registers affect geometry, which is transformed afresh for each draw.
        self.numtex == draw.state.xf(0x103f)
            && self.colours == draw.colours
            && self.constants == draw.constants
            && self
                .images
                .iter()
                .zip(&draw.images)
                .all(|(bound, image)| *bound == image.as_ref().map(|image| (image.id, image.size)))
            && (self.bp_version == draw.state.bank_versions()[6]
                || self.bp[..] == *draw.state.bp_words())
    }
}

pub fn compare(z: u32) -> CompareFunction {
    if z & 1 == 0 {
        return CompareFunction::Always;
    }
    [
        CompareFunction::Never,
        CompareFunction::Less,
        CompareFunction::Equal,
        CompareFunction::LessEqual,
        CompareFunction::Greater,
        CompareFunction::NotEqual,
        CompareFunction::GreaterEqual,
        CompareFunction::Always,
    ][(z >> 1 & 7) as usize]
}

#[cfg(not(target_arch = "wasm32"))]
impl Pass {
    pub const ALL: [Self; 3] = [Self::Main, Self::Alpha, Self::Early];
}

impl Plan {
    /// Its pipelines, in the order of [`Pass::ALL`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn passes(&self) -> [Option<&Pipeline>; 3] {
        [Some(&self.main), self.alpha.as_ref(), self.early.as_ref()]
    }

    pub fn ignores_depth(&self) -> bool {
        self.early.is_none()
            && self.main.ignores_depth()
            && self.alpha.as_ref().is_none_or(Pipeline::ignores_depth)
    }

    pub fn new(draw: &Draw, anisotropy: u8, anisotropic_maps: u8, logic: Logic) -> Self {
        Self::from_state(
            |i| draw.state.bp(i),
            draw.state.xf(0x103f) & 15,
            lod_free_maps(draw),
            anisotropy,
            anisotropic_maps,
            logic,
        )
    }

    /// Whether the pixels under the draw hold the other 24-bit format ([`Logic::repack`]).
    pub fn repack(&self) -> bool {
        self.main.output.repack
    }

    fn from_state(
        bp: impl Fn(u8) -> u32,
        numtex: u32,
        lod: u8,
        anisotropy: u8,
        anisotropic_maps: u8,
        how: Logic,
    ) -> Self {
        let key = Key::new(&bp, numtex).with_lod_free_maps(lod);
        let z = bp(0x40);
        let colour = bp(0x41);
        let format = (bp(0x43) & 7) as u8;
        let has_alpha = format == 1;
        let depth_colour = format == 3 && colour & 8 != 0;
        let constant_alpha = has_alpha && bp(0x42) & 0x100 != 0 && colour & 16 != 0;
        let depth_write = z & 0x11 == 0x11 || depth_colour;
        let logic = (colour & 3 == 2).then_some(colour >> 12 & 15);
        let bitwise = bitwise_logic(colour);
        let exact = bitwise.filter(|_| how.exact);
        let (blend, approximated_logic) = if exact.is_some() {
            (None, false)
        } else {
            blending(colour, has_alpha)
        };
        // The word's bits move to other channels, so a draw that changes only some of them
        // keeps its own channels.
        let whole = colour & 8 != 0 && (!has_alpha || colour & 16 != 0 && !constant_alpha);
        let repack = how.repack && bitwise.is_some() && whole && format <= 1;
        let stored = if repack { format ^ 1 } else { format };
        let keep = logic == Some(5);
        let mut mask = 0;
        if colour & 8 != 0 && !keep && format != 3 {
            mask |= COLOR;
        }
        if colour & 16 != 0 && (!keep || constant_alpha) && format != 3 {
            mask |= ALPHA;
        }
        if repack {
            mask = if stored == 1 { COLOR | ALPHA } else { COLOR };
        }
        let early_update =
            depth_write && bp(0x43) & 64 != 0 && !key.alpha_passes() && !depth_colour;
        let separate_alpha = constant_alpha && (blend.is_some() || exact.is_some());
        let mut main = Pipeline {
            key,
            anisotropy: (anisotropy, anisotropic_maps),
            output: EfbOutput {
                format: (blend.is_none() || repack).then_some(stored),
                constant_alpha: constant_alpha && !separate_alpha,
                truncate_depth: format == 2,
                colour_from_depth: depth_colour,
                logic_constant: match logic {
                    Some(0) => Some(0),
                    Some(10 | 15) => Some(255),
                    _ => None,
                },
                invert_source: logic == Some(12),
                logic: exact.unwrap_or(0),
                repack,
            },
            compare: compare(z),
            depth_write: depth_write && !early_update && !separate_alpha,
            blend,
            mask,
            inputs: VertexInputs::ALL,
        };
        let mut alpha = separate_alpha.then(|| {
            let mut alpha = main.clone();
            alpha.mask = ALPHA;
            alpha.blend = None;
            alpha.output.format = Some(format);
            alpha.output.constant_alpha = true;
            alpha.output.logic_constant = None;
            alpha.output.invert_source = false;
            alpha.output.logic = 0;
            alpha.depth_write = depth_write && !early_update;
            main.mask &= !ALPHA;
            alpha
        });
        let mut early = early_update.then(|| {
            let mut early = main.clone();
            early.key = Key::new(
                &|i| match i {
                    0xf3 => (7 << 16) | (7 << 19),
                    0x43 => bp(i),
                    _ => 0,
                },
                0,
            );
            early.anisotropy = (1, 0);
            early.mask = 0;
            early.blend = None;
            early.depth_write = true;
            early
        });
        let inputs = early.as_ref().map_or_else(
            || VertexInputs::of(&main.key),
            |early| VertexInputs::of(&main.key).union(VertexInputs::of(&early.key)),
        );
        for pipeline in std::iter::once(&mut main)
            .chain(alpha.as_mut())
            .chain(early.as_mut())
        {
            pipeline.inputs = inputs;
        }
        Self {
            general: false,
            compiled: [None; 3],
            main,
            alpha,
            early,
            bitwise_logic: bitwise.is_some(),
            approximated_logic,
            layout: geometry::Layout::new(inputs),
        }
    }
}

/// Only the register inputs to the CPU draw plan. No vertices, texels,
/// addresses, or compiled shader text are persisted. The same plan builder
/// and cache key apply to a replayed description and a real draw.
impl Plan {
    fn pipeline_words() -> impl Iterator<Item = u8> {
        [0, 0x40, 0x41, 0x42, 0x43, 0xf1, 0xf3, 0xf5]
            .into_iter()
            .chain(0x10..=0x1f)
            .chain(0x25..=0x2f)
            .chain(0xc0..=0xdf)
            .chain(0xf6..=0xfd)
    }

    pub fn description(draw: &Draw, anisotropic_maps: u8, repack: bool) -> Vec<u32> {
        let flags = (draw.state.xf(0x103f) & 15)
            | u32::from(lod_free_maps(draw)) << 8
            | u32::from(anisotropic_maps) << 16
            | u32::from(repack) << 24;
        std::iter::once(flags)
            .chain(Self::pipeline_words().map(|i| draw.state.bp(i)))
            .collect()
    }

    pub fn from_description(words: &[u32], anisotropy: u8, exact_logic: bool) -> Option<Self> {
        let (&flags, words) = words.split_first()?;
        if words.len() != Self::pipeline_words().count() {
            return None;
        }
        let mut bp = [0; 256];
        for (index, word) in Self::pipeline_words().zip(words) {
            bp[usize::from(index)] = word & 0x00ff_ffff;
        }
        Some(Self::from_state(
            |i| bp[usize::from(i)],
            flags & 15,
            (flags >> 8) as u8,
            anisotropy,
            if anisotropy > 1 {
                (flags >> 16) as u8
            } else {
                0
            },
            Logic {
                exact: exact_logic,
                repack: flags & 1 << 24 != 0,
            },
        ))
    }
}

/// The draw's texture maps that sample the same at every level of detail
/// ([`Key::with_lod_free_maps`]). The texture bound for a map has the image's levels: an upload
/// has all of them, and a retained EFB copy stands only for a one-level image.
fn lod_free_maps(draw: &Draw) -> u8 {
    draw.images
        .iter()
        .enumerate()
        .fold(0, |mask, (map, image)| match image {
            Some(image) => {
                let unit = (map / 4 * 32 + map % 4) as u8;
                let sampling =
                    Sampling::new(draw.state.bp(0x80 + unit), draw.state.bp(0x84 + unit));
                if sampling.depends_on_gradients(image.levels.len()) {
                    mask
                } else {
                    mask | 1 << map
                }
            }
            None => mask,
        })
}

impl Pipeline {
    pub fn shader(&self) -> (&Key, EfbOutput, (u8, u8)) {
        (&self.key, self.output, self.anisotropy)
    }

    pub fn module<B: Backend>(&self, gfx: &B, multisampled: bool, replacements: bool) -> Shader {
        crate::source::trimmed(
            gfx,
            &self.key,
            self.output,
            self.anisotropy,
            multisampled,
            replacements,
        )
    }

    /// The depth test and write the pipeline was made with.
    pub fn depth_state(&self) -> DepthState {
        DepthState {
            compare: self.compare,
            write: self.depth_write,
        }
    }

    /// Whether the pipeline neither tests nor writes depth, so it draws the same in a render
    /// pass without the depth buffer ([`Self::compile`] with `depth_buffer` false). A shader
    /// that outputs `frag_depth` needs the depth buffer even so: WebGPU rejects such a pipeline
    /// without a depth attachment.
    pub fn ignores_depth(&self) -> bool {
        self.compare == CompareFunction::Always
            && !self.depth_write
            && !writes_frag_depth(&self.key, self.output)
    }

    /// The render pipeline, for a render pass with the depth buffer when `depth_buffer` is
    /// set and without it otherwise (only for a pipeline that [ignores depth](Self::ignores_depth)).
    pub fn compile<B: Backend>(
        &self,
        gfx: &B,
        module: Shader,
        samples: u32,
        depth_buffer: bool,
        replacements: bool,
    ) -> alchemii_gfx::Pipeline {
        gfx.create_pipeline(&self.desc(module, samples, depth_buffer, replacements))
    }

    pub fn desc(
        &self,
        module: Shader,
        samples: u32,
        depth_buffer: bool,
        replacements: bool,
    ) -> PipelineDesc {
        PipelineDesc {
            logic_op: self.output.logic,
            ..self.state("fs_main", depth_buffer).desc(
                module,
                samples,
                Some(self.inputs),
                replacements,
            )
        }
    }

    fn state(&self, fragment: &'static str, depth_buffer: bool) -> Fixed {
        Fixed {
            compare: self.compare,
            depth_write: self.depth_write,
            blend: self.blend,
            mask: self.mask,
            fragment,
            depth_buffer,
        }
    }

    pub fn fixed(&self, pass: Pass, depth_buffer: bool) -> Fixed {
        let fragment = match (pass, writes_frag_depth(&self.key, self.output)) {
            (Pass::Main, false) => "fs_main",
            (Pass::Main, true) => "fs_depth",
            (Pass::Alpha, false) => "fs_alpha",
            (Pass::Alpha, true) => "fs_alpha_depth",
            (Pass::Early, false) => "fs_early",
            (Pass::Early, true) => "fs_early_depth",
        };
        let mut fixed = self.state(fragment, depth_buffer);
        if fixed.mask == 0 {
            // Blending changes nothing where no channel is written.
            fixed.blend = None;
        }
        fixed
    }
}

impl Fixed {
    /// Whether the two differ at most in the depth test and attachment, which the shader's
    /// compiled code does not depend on.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn same_code(&self, other: &Self) -> bool {
        (self.blend, self.mask, self.fragment) == (other.blend, other.mask, other.fragment)
    }

    /// Further states games blend with, one for each piece of compiled code.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn rarer() -> impl Iterator<Item = Self> {
        const SUBTRACT: u32 = 0x801;
        let factors = |source: u32, destination: u32| 1 | source << 8 | destination << 5;
        let main = [
            (0, vec![ALPHA]),
            (factors(4, 1), vec![color_write::ALL, ALPHA]),
            (factors(4, 5), vec![ALPHA]),
            (factors(1, 1), vec![ALPHA]),
            (factors(1, 5), vec![COLOR, color_write::ALL, ALPHA]),
            (factors(0, 5), vec![COLOR, color_write::ALL, ALPHA]),
            (SUBTRACT, vec![COLOR, color_write::ALL, ALPHA]),
        ];
        let main = main
            .into_iter()
            .flat_map(|(mode, masks)| masks.into_iter().map(move |mask| (mode, mask, "fs_main")));
        let others = [
            (0, ALPHA, "fs_alpha"),
            (0, COLOR, "fs_depth"),
            (factors(1, 1), COLOR, "fs_depth"),
            (factors(4, 1), COLOR, "fs_depth"),
        ];
        main.chain(others).map(|(mode, mask, fragment)| Self {
            compare: CompareFunction::LessEqual,
            depth_write: false,
            blend: blending(mode, true).0,
            mask,
            fragment,
            depth_buffer: true,
        })
    }

    /// Common fixed-function states. No guest draw descriptions or shaders
    /// are required to construct these.
    pub fn startup() -> impl Iterator<Item = Fixed> {
        use CompareFunction::*;
        let mut variants = Vec::new();
        let rgb = COLOR;
        let all = color_write::ALL;
        let alpha = ALPHA;
        let mut add = |compare, depth_write, mask, factors: Option<(u32, u32)>| {
            let blend = factors.and_then(|(s, d)| blending(1 | s << 8 | d << 5, true).0);
            let fixed = Fixed {
                compare,
                depth_write,
                blend,
                mask,
                fragment: "fs_main",
                depth_buffer: true,
            };
            variants.push(fixed);
            if compare == Always && !depth_write {
                variants.push(Fixed {
                    depth_buffer: false,
                    ..fixed
                });
            }
        };
        for (compare, write) in [
            (Always, false),
            (LessEqual, false),
            (LessEqual, true),
            (Always, true),
        ] {
            for mask in [rgb, all] {
                add(compare, write, mask, None);
                add(compare, write, mask, Some((4, 5)));
            }
            if !write {
                add(compare, write, rgb, Some((1, 1)));
                add(compare, write, rgb, Some((4, 1)));
                add(compare, write, all, Some((1, 1)));
                add(compare, write, all, Some((0, 2)));
                add(compare, write, rgb, Some((0, 2)));
            }
        }
        for (mask, s, d) in [(alpha, 7, 1), (all, 7, 6), (rgb, 1, 0), (rgb, 3, 1)] {
            add(Always, false, mask, Some((s, d)));
        }
        add(Always, true, 0, None);
        for compare in [Always, LessEqual] {
            for (mask, blend) in [
                (0, None),
                (rgb, blending(1 | 4 << 8 | 5 << 5, true).0),
                (all, None),
            ] {
                variants.push(Fixed {
                    compare,
                    depth_write: true,
                    blend,
                    mask,
                    fragment: "fs_depth",
                    depth_buffer: true,
                });
            }
            variants.push(Fixed {
                compare,
                depth_write: true,
                blend: None,
                mask: 0,
                fragment: "fs_early",
                depth_buffer: true,
            });
        }
        variants.into_iter()
    }

    /// The pipeline's description: specialised to the draw's vertex inputs, or general.
    pub fn desc(
        &self,
        module: Shader,
        samples: u32,
        specialised: Option<VertexInputs>,
        replacements: bool,
    ) -> PipelineDesc {
        let vertices = geometry::Layout::new(specialised.unwrap_or(VertexInputs::ALL));
        PipelineDesc {
            write_mask: self.mask,
            samples,
            depth: self.depth_buffer.then_some(DepthState {
                compare: self.compare,
                write: self.depth_write,
            }),
            blend: self.blend,
            vertex: Some(VertexLayout {
                stride: vertices.stride() as u32,
                attributes: vertices.attributes(),
            }),
            ..PipelineDesc::new(
                PipelineKind::Gx,
                module,
                "vs_main",
                self.fragment,
                alchemii_gfx::Binding::gx(replacements),
            )
        }
    }
}

fn blending(mode: u32, has_alpha: bool) -> (Option<BlendState>, bool) {
    use BlendFactor::*;
    use BlendOperation::*;
    let comp = |src_factor, dst_factor, operation| BlendComponent {
        src_factor,
        dst_factor,
        operation,
    };
    let both = |component| {
        Some(BlendState {
            color: component,
            alpha: component,
        })
    };
    if mode & 1 != 0 {
        if mode & 0x800 != 0 {
            return (both(comp(One, One, ReverseSubtract)), false);
        }
        let select = |n, for_source, alpha| match n {
            0 => Zero,
            1 => One,
            2 if for_source && !has_alpha && alpha => One,
            3 if for_source && !has_alpha && alpha => Zero,
            2 if for_source && alpha => DstAlpha,
            3 if for_source && alpha => OneMinusDstAlpha,
            2 if for_source => Dst,
            3 if for_source => OneMinusDst,
            2 if alpha => SrcAlpha,
            3 if alpha => OneMinusSrcAlpha,
            2 => Src,
            3 => OneMinusSrc,
            4 => SrcAlpha,
            5 => OneMinusSrcAlpha,
            6 if has_alpha => DstAlpha,
            6 => One,
            _ if has_alpha => OneMinusDstAlpha,
            _ => Zero,
        };
        return (
            Some(BlendState {
                color: comp(
                    select(mode >> 8 & 7, true, false),
                    select(mode >> 5 & 7, false, false),
                    Add,
                ),
                alpha: comp(
                    select(mode >> 8 & 7, true, true),
                    select(mode >> 5 & 7, false, true),
                    Add,
                ),
            }),
            false,
        );
    }
    if mode & 2 == 0 {
        return (None, false);
    }
    // WebGPU has no logic-operation pipeline state. Match constants and copies and
    // approximate bitwise binary operations with componentwise fixed-function blend.
    let (component, approximate) = match mode >> 12 & 15 {
        0 | 3 | 5 | 12 | 15 => return (None, false),
        1 => (comp(One, One, Min), true),
        2 => (comp(One, OneMinusSrc, Subtract), true),
        4 => (comp(One, One, ReverseSubtract), true),
        6 => (comp(OneMinusDst, OneMinusSrc, Add), true),
        7 => (comp(One, One, Max), true),
        8 => (comp(One, One, Min), true),
        9 => (comp(Dst, OneMinusSrc, Add), true),
        10 => (comp(OneMinusDst, Zero, Add), false),
        11 => (comp(One, OneMinusDst, Add), true),
        13 => (comp(OneMinusSrc, One, Add), true),
        14 => (comp(OneMinusDst, OneMinusSrc, Add), true),
        _ => (comp(OneMinusDst, One, Add), true),
    };
    (both(component), approximate)
}

#[cfg(test)]
mod tests {
    use alchemii_gx::Primitive;
    use alchemii_shader::trimmed_efb_wgsl;

    use super::*;
    use crate::fast_tests::state;

    /// The main pipeline of a draw that neither tests nor writes depth, in EFB pixel format
    /// `format`, with z-texture register `z_texture`.
    fn main(format: u32, z_texture: u32) -> Pipeline {
        let draw = Draw {
            state: state(
                &[],
                &[],
                &[(0x40, 0), (0x41, 8 | 16), (0x43, format), (0xf5, z_texture)],
            ),
            primitive: Primitive::Triangles,
            vertices: Vec::new(),
            colours: [[0; 4]; 4],
            constants: [[0; 4]; 4],
            images: Default::default(),
            copy_dependencies: Vec::new(),
        };
        let plan = Plan::new(&draw, 1, 0, Logic::default());
        assert!(plan.alpha.is_none() && plan.early.is_none());
        plan.main
    }

    fn outputs_frag_depth(pipeline: &Pipeline) -> bool {
        let (key, output, _) = pipeline.shader();
        trimmed_efb_wgsl(key, output, 1, 0, false, false).contains("frag_depth")
    }

    /// The main pipeline's shader for a one-stage draw that samples map 0 through coordinate 0,
    /// with sampler mode `mode` and LOD word `lod`, from an image of `levels` levels.
    fn textured_shader(mode: u32, lod: u32, levels: usize) -> String {
        let image = alchemii_render::Image {
            id: 1,
            size: [8, 8],
            format: 6,
            source: None,
            levels: vec![Vec::new(); levels].into(),
            palette: None,
            key_mip: None,
            key_unavailable: false,
            retained_mips: None,
        };
        let mut images: [Option<std::sync::Arc<alchemii_render::Image>>; 8] = Default::default();
        images[0] = Some(std::sync::Arc::new(image));
        let draw = Draw {
            state: state(
                &[],
                &[(0x103f, 1)],
                &[
                    (0x00, 1),
                    (0x28, (1 << 6) | (7 << 7)),
                    (0xc0, 8),
                    (0x80, mode),
                    (0x84, lod),
                    (0x41, 8 | 16),
                ],
            ),
            primitive: Primitive::Triangles,
            vertices: Vec::new(),
            colours: [[0; 4]; 4],
            constants: [[0; 4]; 4],
            images,
            copy_dependencies: Vec::new(),
        };
        let plan = Plan::new(&draw, 1, 0, Logic::default());
        let words = Plan::description(&draw, 0, false);
        let cached = Plan::from_description(&words, 1, false).unwrap();
        assert_eq!(cached.main, plan.main);
        assert_eq!(cached.alpha, plan.alpha);
        assert_eq!(cached.early, plan.early);
        assert!(Plan::from_description(&words[1..], 1, false).is_none());
        let (key, output, _) = plan.main.shader();
        trimmed_efb_wgsl(key, output, 1, 0, false, false)
    }

    #[test]
    fn samples_skip_gradients_only_when_the_level_of_detail_cannot_matter() {
        let linear = (1 << 4) | (1 << 7);
        let level = |mode, lod, levels| {
            textured_shader(mode, lod, levels).contains("round(textureSampleLevel")
        };
        // One level, the same filter both ways: any level of detail samples the same.
        assert!(level(linear, 0, 1));
        assert!(level(0, 0, 1));
        // Linear magnification but point minification: the level of detail picks the filter.
        assert!(!level(1 << 4, 0x40 << 8, 1));
        // Mipmapped with a range of levels: gradients choose the level.
        let mipmapped = linear | (2 << 5);
        assert!(!level(mipmapped, 0x40 << 8, 4));
        // A positive fixed LOD still needs explicit level selection.
        assert!(!level(mipmapped, (0x20 << 8) | 0x20, 4));
        // Matching filters make the LOD immaterial when mip filtering is off.
        assert!(level(linear, 0x40 << 8, 4));
    }

    #[test]
    fn a_shader_writing_frag_depth_does_not_ignore_depth() {
        // RGB8_Z24 without a z-texture: no depth output, so no depth buffer needed.
        let plain = main(0, 0);
        assert!(!outputs_frag_depth(&plain));
        assert!(plain.ignores_depth());
        // RGB565_Z16 truncates the depth it outputs.
        let truncated = main(2, 0);
        assert!(outputs_frag_depth(&truncated));
        assert!(!truncated.ignores_depth());
        // A z-texture (operation 1, add) replaces the depth.
        let z_texture = main(0, 1 << 2);
        assert!(outputs_frag_depth(&z_texture));
        assert!(!z_texture.ignores_depth());
    }

    #[test]
    fn a_logic_operation_on_the_other_format_writes_the_channels_that_hold_its_bits() {
        let plan = |format: u32, mode: u32, exact: bool| {
            let mut draw = Draw {
                state: state(&[], &[], &[(0x41, mode), (0x43, format)]),
                primitive: Primitive::Triangles,
                vertices: Vec::new(),
                colours: [[0; 4]; 4],
                constants: [[0; 4]; 4],
                images: Default::default(),
                copy_dependencies: Vec::new(),
            };
            draw.colours[0] = [1; 4];
            let logic = Logic {
                exact,
                repack: true,
            };
            let plan = Plan::new(&draw, 1, 0, logic);
            let words = Plan::description(&draw, 0, plan.repack());
            let cached = Plan::from_description(&words, 1, exact).unwrap();
            assert_eq!(cached.main, plan.main);
            plan
        };
        let or = 7 << 12 | 2;
        // RGB8 has no alpha to write, but its 24 bits include that of RGBA6.
        let onto_rgba6 = plan(0, or | 8, true);
        assert_eq!(onto_rgba6.main.mask, color_write::ALL);
        assert_eq!(onto_rgba6.main.output.format, Some(1));
        assert_eq!(onto_rgba6.main.output.logic, 7);
        assert!(onto_rgba6.main.blend.is_none() && !onto_rgba6.approximated_logic);
        let blended = plan(0, or | 8, false);
        assert!(blended.repack() && blended.approximated_logic && blended.main.blend.is_some());
        assert_eq!(plan(1, or | 24, true).main.mask, COLOR);
        // Only some of the bits, an operation that ignores the pixels, and a blend.
        for (format, mode) in [(1, or | 8), (1, or | 16), (0, 3 << 12 | 2 | 8), (0, 1 | 8)] {
            assert!(!plan(format, mode, true).repack());
        }
    }
}
