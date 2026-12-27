#![cfg_attr(test, allow(clippy::unwrap_used))]

//! GX vertex transformation, lighting and clipping (spec 04a).

#![forbid(unsafe_code)]

use alchemii_gx::{Primitive, State, Vertex};

#[cfg(test)]
mod fast_tests;
mod lanes;
mod prepare;
#[cfg(test)]
mod reference;
#[cfg(test)]
mod tests;

/// A projected vertex and its interpolants.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
    pub colours: [[f32; 4]; 2],
    pub textures: [[f32; 3]; 8],
}

/// A visible primitive in screen space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    Triangle([Point; 3]),
    Line([Point; 2]),
    Point(Point),
}

#[derive(Clone, Copy, Debug, Default)]
struct ClipVertex {
    clip: [f32; 4],
    colours: [[f32; 4]; 2],
    textures: [[f32; 3]; 8],
}

#[derive(Clone, Copy, Default)]
struct Prepared {
    vertex: ClipVertex,
    screen: [f32; 4],
    /// [`device_position`] of `screen`, when the draw has a device size.
    device: [f32; 4],
    source: usize,
    outside: u8,
    valid: bool,
}

/// A projected vertex borrowing the interpolants stored by the transform.
#[derive(Clone, Copy, Debug)]
pub struct PointRef<'a> {
    /// Projected x, y, z and clip-space w.
    pub position: [f32; 4],
    /// [`device_position`] of `position` as emitted, for draws emitted with a device size
    /// ([`TransformCache::emit_shapes_device`]); zero otherwise.
    pub device: [f32; 4],
    vertex: &'a ClipVertex,
    source: usize,
    channel_count: u8,
    tex_count: u8,
}

impl<'a> PointRef<'a> {
    /// Colour channels in order, with omitted trailing channels equal to zero.
    pub fn colours(&self) -> &'a [[f32; 4]] {
        &self.vertex.colours[..usize::from(self.channel_count)]
    }

    /// Texture coordinates in order, with omitted trailing coordinates equal to zero.
    pub fn textures(&self) -> &'a [[f32; 3]] {
        &self.vertex.textures[..usize::from(self.tex_count)]
    }

    /// Index of the original vertex in this draw, or none for a clipped point.
    pub fn source_index(&self) -> Option<usize> {
        self.source.checked_sub(1)
    }

    /// Copies the vertex into an owned point, including its full interpolant arrays.
    pub fn to_point(self) -> Point {
        let [x, y, z, w] = self.position;
        let mut colours = [[0.0; 4]; 2];
        let mut textures = [[0.0; 3]; 8];
        colours[..self.colours().len()].copy_from_slice(self.colours());
        textures[..self.textures().len()].copy_from_slice(self.textures());
        Point {
            x,
            y,
            z,
            w,
            colours,
            textures,
        }
    }
}

/// A visible primitive whose points are borrowed for the duration of the emit callback.
pub enum ShapeRef<'a> {
    Triangle([PointRef<'a>; 3]),
    Line([PointRef<'a>; 2]),
    Point(PointRef<'a>),
}

/// Appends the visible shapes of one draw to `out`, in drawing order.
pub fn transform(state: &State, primitive: Primitive, vertices: &[Vertex], out: &mut Vec<Shape>) {
    emit_shapes(state, primitive, vertices, |shape| {
        out.push(match shape {
            ShapeRef::Triangle(points) => Shape::Triangle(points.map(PointRef::to_point)),
            ShapeRef::Line(points) => Shape::Line(points.map(PointRef::to_point)),
            ShapeRef::Point(point) => Shape::Point(point.to_point()),
        });
    });
}

/// Emits the visible shapes of one draw in drawing order with borrowed interpolants.
pub fn emit_shapes(
    state: &State,
    primitive: Primitive,
    vertices: &[Vertex],
    emit: impl FnMut(ShapeRef<'_>),
) {
    emit_shapes_mapped(state, primitive, vertices, None, emit);
}

/// Presentation-only adjustment applied before clipping and viewport projection.
#[derive(Clone, Copy)]
pub struct HorizontalMapping {
    /// Multiplier for the horizontal clip numerator.
    pub clip_scale: f32,
    /// Multiplier for the viewport's horizontal coordinates.
    pub viewport_scale: f32,
    /// Translation in EFB pixels after scaling.
    pub viewport_shift: f32,
}

/// Counts for `--stats`: what the CPU vertex transform did, per path, and how often a draw
/// had to rebuild its draw-constant setup. Vertex counts are vertices handed to the per-vertex
/// transform, including ones whose position turns out not to be finite.
#[derive(Debug, Default, Clone, Copy)]
pub struct Statistics {
    /// Draws and vertices transformed.
    pub draws: u64,
    pub vertices: u64,
    /// Vertices whose transform needed only the position: no normal, no lit channel and no
    /// texture coordinate.
    pub position_only_vertices: u64,
    /// Vertices with a transformed and normalised normal for lighting.
    pub normal_vertices: u64,
    /// Vertex colour channels by kind (one count per vertex and channel): constant, vertex
    /// colour (whole or partial) and lit.
    pub constant_channels: u64,
    pub vertex_channels: u64,
    pub lit_channels: u64,
    /// Light evaluations (one per vertex, lit channel half and enabled light).
    pub light_evaluations: u64,
    /// Texture coordinates (one per vertex and coordinate) by path: the regular path's matrix
    /// transform of a vertex texture coordinate, its reuse of an earlier identical coordinate,
    /// and the general generator's matrix, emboss, colour and zero sources.
    pub regular_coords: u64,
    pub reused_coords: u64,
    pub matrix_coords: u64,
    pub emboss_coords: u64,
    pub colour_coords: u64,
    pub zero_coords: u64,
    /// Of all coordinates, those with a dual (post) transform.
    pub dual_coords: u64,
    /// Draws by matrix-index mode: every index constant for the draw, the position (and
    /// normal) matrix varying per vertex, a texture matrix varying per vertex.
    pub constant_matrix_draws: u64,
    pub varying_position_draws: u64,
    pub varying_texture_draws: u64,
    /// Draw-constant setup: draws that re-read changed registers, colour-channel rebuilds,
    /// texture-generator rebuilds, lights loaded and matrices loaded.
    pub register_updates: u64,
    pub channel_rebuilds: u64,
    pub texgen_rebuilds: u64,
    pub light_loads: u64,
    pub matrix_loads: u64,
    /// Blocks of vertices prepared before assembly, the groups of lanes they took, and the
    /// lanes of those groups left spare at the end of a block.
    pub blocks: u64,
    pub lane_groups: u64,
    pub spare_lanes: u64,
    /// Vertices whose device position the lanes worked out for packing.
    pub device_vertices: u64,
    /// The fast transform ([`TransformCache::emit_fast`]): draws it took and their vertices,
    /// the vertices it packed (those of triangles it kept), draws it left to the exact
    /// transform (with their vertices), and draws it dropped whole because they cull both
    /// faces; and of its draws' triangles, those it handed to the exact transform because they
    /// reach in front of the near plane, and those it dropped, outside a clip plane or culled.
    pub fast_draws: u64,
    pub fast_vertices: u64,
    pub fast_packed_vertices: u64,
    pub fast_exact_triangles: u64,
    pub fast_dropped_triangles: u64,
    pub fast_fallback_draws: u64,
    pub fast_fallback_vertices: u64,
    pub fast_culled_draws: u64,
    /// Draws whose registers and draw-constant matrix indices were those of the draw before,
    /// which kept that draw's matrices and texture inputs as they were, and fast draws whose
    /// registers left the fast transform's projection to the device as it was.
    pub setup_reuses: u64,
    pub fast_plan_reuses: u64,
}

impl Statistics {
    /// The `--stats` lines, prefixed `transform_`.
    pub fn lines(&self) -> [String; 5] {
        [
            format!(
                "transform_draws={} transform_vertices={} transform_position_only_vertices={} transform_normal_vertices={}",
                self.draws, self.vertices, self.position_only_vertices, self.normal_vertices,
            ),
            format!(
                "transform_constant_channels={} transform_vertex_channels={} transform_lit_channels={} transform_light_evaluations={}",
                self.constant_channels,
                self.vertex_channels,
                self.lit_channels,
                self.light_evaluations,
            ),
            format!(
                "transform_regular_coords={} transform_reused_coords={} transform_matrix_coords={} transform_emboss_coords={} transform_colour_coords={} transform_zero_coords={} transform_dual_coords={}",
                self.regular_coords,
                self.reused_coords,
                self.matrix_coords,
                self.emboss_coords,
                self.colour_coords,
                self.zero_coords,
                self.dual_coords,
            ),
            format!(
                "transform_constant_matrix_draws={} transform_varying_position_draws={} transform_varying_texture_draws={} transform_register_updates={} transform_channel_rebuilds={} transform_texgen_rebuilds={} transform_light_loads={} transform_matrix_loads={} transform_setup_reuses={} transform_fast_plan_reuses={}",
                self.constant_matrix_draws,
                self.varying_position_draws,
                self.varying_texture_draws,
                self.register_updates,
                self.channel_rebuilds,
                self.texgen_rebuilds,
                self.light_loads,
                self.matrix_loads,
                self.setup_reuses,
                self.fast_plan_reuses,
            ),
            format!(
                "transform_blocks={} transform_lane_groups={} transform_spare_lanes={} transform_lanes={} transform_device_vertices={}",
                self.blocks,
                self.lane_groups,
                self.spare_lanes,
                prepare::LANES,
                self.device_vertices,
            ),
        ]
    }
}

/// Per-vertex work of one draw's configuration, counted once per draw for [`Statistics`].
#[derive(Clone, Copy, Default)]
struct VertexWork {
    normal: bool,
    constant_channels: u8,
    vertex_channels: u8,
    lit_channels: u8,
    light_evaluations: u8,
    regular_coords: u8,
    reused_coords: u8,
    matrix_coords: u8,
    emboss_coords: u8,
    colour_coords: u8,
    zero_coords: u8,
    dual_coords: u8,
}

/// Reusable per-renderer transform cache avoiding redundant XF/CP/BP register
/// parsing across consecutive draws.
#[derive(Default)]
pub struct TransformCache {
    draw: DrawTransform,
    slots: Vec<Prepared>,
    clip_scratch: [[ClipVertex; 10]; 2],
    stats: Statistics,
    /// The fast transform's scratch ([`Self::emit_fast`]): each group of vertices' positions,
    /// the triangles kept, the vertices packed (a mask per group), each vertex's place among
    /// them, their packed bytes when the draw then expands them into separate triangles, and the
    /// corners of the triangles handed to the exact transform.
    fast_points: Vec<prepare::FastGroup>,
    fast_kept: Vec<[u32; 3]>,
    fast_alive: Vec<u8>,
    fast_slots: Vec<u32>,
    fast_vertices: Vec<u8>,
    fast_exact: Vec<Vertex>,
    fast_exact_corners: Vec<[u32; 3]>,
    /// The fast draw whose position pass [`Self::begin_fast`] has done and whose packing
    /// [`Self::finish_fast`] is to do.
    fast_pending: Option<PendingFast>,
    /// The fast transform's projection to the device of the draw before, with the XF-register
    /// and BP stamps and the device size (as bits) it was worked out for; none when the draw
    /// could not take the fast transform.
    fast_geometry: Option<([u64; 2], [u32; 2], Option<prepare::FastPlan>)>,
}

/// What [`TransformCache::begin_fast`] found of a draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastPass {
    /// The draw needs the exact transform; nothing was done.
    Exact,
    /// Of this many vertices, no triangle is left to pack: the draw packs nothing.
    Done(usize),
    /// Of this many vertices, triangles are left: [`TransformCache::finish_fast`] packs them.
    Pending(usize),
}

#[derive(Clone, Copy)]
struct PendingFast {
    plan: prepare::FastPlan,
    count: usize,
    /// Whether every triangle is kept and every vertex belongs to one.
    every: bool,
}

/// What each vertex of [`TransformCache::emit_fast`] carries after its device position: the
/// colour channels in `rasters` (bits 0 and 1), then the texture coordinates in `coords`, in
/// order, four and three `f32` each. A channel or coordinate the draw does not have is zero.
/// This is the CPU-path vertex layout of those inputs.
#[derive(Clone, Copy, Debug)]
pub struct FastOutput {
    pub rasters: u8,
    pub coords: u8,
    /// The device width and height in EFB pixels.
    pub device: [f32; 2],
    /// Whether strips, fans and quads share their vertices through indices; triangle lists
    /// never use indices.
    pub indexed: bool,
}

impl FastOutput {
    /// The bytes of one vertex.
    pub fn stride(&self) -> usize {
        16 + 16 * (self.rasters & 3).count_ones() as usize + 12 * self.coords.count_ones() as usize
    }
}

/// Whether the order of a draw's triangles can show beyond the triangles of equal depth: it
/// blends or combines them with the picture, or the depth test does not choose among them.
fn ordered(state: &State) -> bool {
    const BLENDS: u32 = 3;
    const TESTS_AND_WRITES_DEPTH: u32 = 1 | 1 << 4;
    state.bp(0x41) & BLENDS != 0
        || state.bp(0x40) & TESTS_AND_WRITES_DEPTH != TESTS_AND_WRITES_DEPTH
}

/// `count` vertices of one draw, or of the draws that have `counts` of them in turn, unless
/// that is empty.
#[derive(Clone, Copy)]
struct FastDraws<'a> {
    primitive: Primitive,
    count: usize,
    counts: &'a [u16],
}

impl FastDraws<'_> {
    fn triangles(self) -> usize {
        if self.counts.is_empty() {
            return triangle_count(self.primitive, self.count);
        }
        self.counts
            .iter()
            .map(|&count| triangle_count(self.primitive, usize::from(count)))
            .sum()
    }
}

/// Sorts the triangles of the fast transform's position pass over the vertices of `draws`,
/// whose positions are `points`: appends those kept to
/// `kept` and those the exact transform takes (reaching past one of the plan's `exact_planes`,
/// past a side of the viewport at depths further apart than its `side_ratio`, or with an area
/// that is not finite) to `exact`, as their corners, and drops the rest: those wholly
/// outside a GX clip plane, and those GX culls by their winding with `culling` (not 3). The
/// triangles are in drawing order, with the corner order (and so the winding) of the exact
/// transform's triangles: every other strip triangle swaps its last two corners.
fn sort_triangles(
    draws: FastDraws<'_>,
    points: &[prepare::FastGroup],
    plan: &prepare::FastPlan,
    culling: u32,
    kept: &mut Vec<[u32; 3]>,
    exact: &mut Vec<[u32; 3]>,
) {
    // `accept` of a finite area: one that is not zero, of a sign the culling keeps.
    let keep_positive = matches!(culling, 0 | 1);
    let keep_negative = matches!(culling, 0 | 2);
    // Each triangle is written at the end of those kept and counted only when kept, so the
    // loop has no branch on the winding.
    let start = kept.len();
    kept.resize(start + draws.triangles(), [0; 3]);
    let mut end = start;
    // One loop for each primitive, with the triangle's corners from its number.
    #[inline(always)]
    fn each(
        triangles: impl Iterator<Item = [usize; 3]>,
        points: &[prepare::FastGroup],
        (exact_planes, side_ratio): (u32, f32),
        [keep_positive, keep_negative]: [bool; 2],
        kept: &mut [[u32; 3]],
        end: &mut usize,
        exact: &mut Vec<[u32; 3]>,
    ) {
        for corners in triangles {
            let [a, b, c] = corners.map(|vertex| prepare::FastGroup::code(points, vertex));
            let triangle = corners.map(|corner| corner as u32);
            let outside = a & b & c != 0;
            // The device y axis points up where the exact transform's screen y points down,
            // so its area has the other sign. It is used only for a triangle in front of the
            // eye.
            let [[ax, ay], [bx, by], [cx, cy]] =
                corners.map(|vertex| prepare::FastGroup::ndc(points, vertex));
            let area = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
            let reaches = a | b | c;
            let apart = || {
                let [a, b, c] = corners.map(|vertex| prepare::FastGroup::w(points, vertex));
                a.max(b).max(c) > a.min(b).min(c) * side_ratio
            };
            if !outside
                && (reaches & exact_planes != 0
                    || reaches & prepare::SIDE_PLANES != 0 && apart()
                    || !area.is_finite())
            {
                exact.push(triangle);
                continue;
            }
            let area = -area;
            let keep = !outside & ((area > 0.0) & keep_positive | (area < 0.0) & keep_negative);
            kept[*end] = triangle;
            *end += usize::from(keep);
        }
    }
    let keep = [keep_positive, keep_negative];
    let exact_planes = (plan.exact_planes, plan.side_ratio);
    let slots = &mut kept[..];
    let at = &mut end;
    let FastDraws {
        primitive,
        count,
        counts,
    } = draws;
    let single = counts.is_empty().then_some(count);
    let mut base = 0;
    for count in counts.iter().map(|&count| count.into()).chain(single) {
        match primitive {
            Primitive::Triangles => each(
                (0..count / 3).map(|n| [3 * n, 3 * n + 1, 3 * n + 2].map(|at| base + at)),
                points,
                exact_planes,
                keep,
                slots,
                at,
                exact,
            ),
            Primitive::Quads => each(
                (0..count / 4 * 2).map(|n| {
                    let first = base + n / 2 * 4;
                    if n & 1 == 0 {
                        [first, first + 1, first + 2]
                    } else {
                        [first, first + 2, first + 3]
                    }
                }),
                points,
                exact_planes,
                keep,
                slots,
                at,
                exact,
            ),
            Primitive::TriangleStrip => each(
                (0..count.saturating_sub(2)).map(|i| {
                    let first = base + i;
                    if i & 1 == 0 {
                        [first, first + 1, first + 2]
                    } else {
                        [first, first + 2, first + 1]
                    }
                }),
                points,
                exact_planes,
                keep,
                slots,
                at,
                exact,
            ),
            Primitive::TriangleFan => each(
                (1..count.saturating_sub(1)).map(|i| [base, base + i, base + i + 1]),
                points,
                exact_planes,
                keep,
                slots,
                at,
                exact,
            ),
            Primitive::Lines | Primitive::LineStrip | Primitive::Points => {}
        }
        base += count;
    }
    kept.truncate(end);
}

/// The triangles of `count` vertices of `primitive`, as [`sort_triangles`] sorts them.
fn triangle_count(primitive: Primitive, count: usize) -> usize {
    match primitive {
        Primitive::Triangles => count / 3,
        Primitive::Quads => count / 4 * 2,
        Primitive::TriangleStrip | Primitive::TriangleFan => count.saturating_sub(2),
        Primitive::Lines | Primitive::LineStrip | Primitive::Points => 0,
    }
}

/// The GX viewport's rectangle as `[left, top, right, bottom]` EFB pixels, in the coordinates
/// of the scissor offset: what the GX x and y clip planes keep. None when it is not finite.
pub fn viewport_bounds(state: &State) -> Option<[f32; 4]> {
    let scale: [f32; 3] = vector(state, 0x101a);
    let origin: [f32; 3] = vector(state, 0x101d);
    let scissor = state.bp(0x59);
    let offset = [
        2.0 * (scissor & 0x3ff) as f32,
        2.0 * ((scissor >> 10) & 0x3ff) as f32,
    ];
    let [x, y] = [0, 1].map(|axis| {
        let centre = origin[axis] - offset[axis];
        let half = scale[axis].abs();
        [centre - half, centre + half]
    });
    let bounds = [x[0], y[0], x[1], y[1]];
    bounds.iter().all(|v| v.is_finite()).then_some(bounds)
}

/// Vertices prepared before their primitives are assembled.
const BLOCK: usize = 48;

impl TransformCache {
    /// What the transform has done so far.
    pub fn statistics(&self) -> Statistics {
        self.stats
    }

    fn count(&mut self, primitive: Primitive, vertices: usize) {
        let vertices = match primitive {
            Primitive::Triangles => vertices / 3 * 3,
            Primitive::Quads => vertices / 4 * 4,
            Primitive::Lines => vertices / 2 * 2,
            Primitive::TriangleStrip | Primitive::TriangleFan if vertices < 2 => 0,
            _ => vertices,
        } as u64;
        let draw = &self.draw;
        let work = draw.work();
        let stats = &mut self.stats;
        stats.draws += 1;
        stats.vertices += vertices;
        let per_vertex = |count: u8| vertices * u64::from(count);
        if !work.normal && work.lit_channels == 0 && draw.viewport.tex_count == 0 {
            stats.position_only_vertices += vertices;
        }
        if work.normal {
            stats.normal_vertices += vertices;
        }
        stats.constant_channels += per_vertex(work.constant_channels);
        stats.vertex_channels += per_vertex(work.vertex_channels);
        stats.lit_channels += per_vertex(work.lit_channels);
        stats.light_evaluations += per_vertex(work.light_evaluations);
        stats.regular_coords += per_vertex(work.regular_coords);
        stats.reused_coords += per_vertex(work.reused_coords);
        stats.matrix_coords += per_vertex(work.matrix_coords);
        stats.emboss_coords += per_vertex(work.emboss_coords);
        stats.colour_coords += per_vertex(work.colour_coords);
        stats.zero_coords += per_vertex(work.zero_coords);
        stats.dual_coords += per_vertex(work.dual_coords);
        let varying_textures = draw.varying_textures();
        if draw.position_matrix.varying {
            stats.varying_position_draws += 1;
        }
        if varying_textures {
            stats.varying_texture_draws += 1;
        }
        if !draw.position_matrix.varying && !varying_textures {
            stats.constant_matrix_draws += 1;
        }
    }

    /// Emits shapes using cached XF/CP/BP state and vertex slots.
    pub fn emit_shapes_mapped(
        &mut self,
        state: &State,
        primitive: Primitive,
        vertices: &[Vertex],
        horizontal: Option<HorizontalMapping>,
        emit: impl FnMut(ShapeRef<'_>),
    ) {
        self.emit(state, primitive, vertices, horizontal, None, emit);
    }

    /// [`Self::emit_shapes_mapped`] with each point's [`PointRef::device`] position for a
    /// device of `[width, height]` EFB pixels, worked out with the transform's vertex lanes for
    /// every unclipped vertex.
    pub fn emit_shapes_device(
        &mut self,
        state: &State,
        primitive: Primitive,
        vertices: &[Vertex],
        horizontal: Option<HorizontalMapping>,
        device: [f32; 2],
        emit: impl FnMut(ShapeRef<'_>),
    ) {
        self.emit(state, primitive, vertices, horizontal, Some(device), emit);
    }

    /// The fast transform of a triangle draw: appends the draw's
    /// triangles to `vertex_bytes` in the layout of `output`, each vertex transformed straight
    /// to its device position, and (for indexed strips, fans and quads) their indices to
    /// `index_bytes`, counting vertices from the start of `vertex_bytes`, which must end at a
    /// whole vertex. Unlike the exact transform it leaves the division by w and the clipping of
    /// what is left of each triangle to the GPU, does not snap positions to sixteenths of a
    /// pixel, works out only the colours and coordinates `output` carries (and those they read),
    /// and fuses its multiply-adds. The caller limits drawing to [`viewport_bounds`], which the
    /// GX x and y clip planes keep.
    ///
    /// It works in two passes. The first works out every vertex's position alone; triangles
    /// wholly outside a GX clip plane, and those GX culls by their winding, are then dropped as
    /// the exact transform drops them, and only the vertices of the triangles left are lit,
    /// given coordinates and packed: each once, in draw order, through indices for indexed
    /// draws, and once per triangle corner otherwise.
    ///
    /// Triangles reaching in front of the GX near clip plane or behind the eye (and, for a
    /// depth range the GPU's clip planes do not match, past the far plane) are left out and
    /// handed afterwards, in order, through the exact transform to `exact`, with the buffers,
    /// to be packed after the rest of the draw. The GPU would clip them too, but would
    /// interpolate their colours along the clipped edges in screen space rather than in clip
    /// space, which is far off when a corner is near or behind the eye.
    ///
    /// Returns the vertices transformed, or none, with the buffers as they were, when the
    /// draw needs the exact transform: lines and points, positions that are not finite, and
    /// depth ranges reaching outside the device's.
    #[allow(clippy::too_many_arguments)]
    pub fn emit_fast(
        &mut self,
        state: &State,
        primitive: Primitive,
        vertices: &[Vertex],
        output: FastOutput,
        vertex_bytes: &mut Vec<u8>,
        index_bytes: &mut Vec<u8>,
        exact: impl FnMut(&mut Vec<u8>, &mut Vec<u8>, ShapeRef<'_>),
    ) -> Option<usize> {
        match self.begin_fast(state, primitive, vertices, output.device) {
            FastPass::Exact => None,
            FastPass::Done(count) => Some(count),
            FastPass::Pending(_) => Some(self.finish_fast(
                state,
                primitive,
                vertices,
                output,
                vertex_bytes,
                index_bytes,
                exact,
            )),
        }
    }

    /// The first pass of [`Self::emit_fast`] for a device of `device` EFB pixels: the
    /// positions alone, and which triangles are kept, dropped, or handed to the exact
    /// transform. None of it depends on what each vertex carries, so a caller can leave
    /// choosing that (and its vertex layout) until it knows the draw packs anything. A
    /// [`FastPass::Pending`] draw is then packed by [`Self::finish_fast`], before the cache
    /// transforms anything else.
    pub fn begin_fast(
        &mut self,
        state: &State,
        primitive: Primitive,
        vertices: &[Vertex],
        device: [f32; 2],
    ) -> FastPass {
        self.begin_fast_run(state, primitive, vertices, &[], device)
    }

    /// [`Self::begin_fast`] of the draws that `counts` divides `vertices` into, or of one draw
    /// when it is empty. They are packed as the draws would be one after another. That is not
    /// so for draws of which the exact transform takes a part: a run with one is all left to the
    /// caller ([`FastPass::Exact`]), to be drawn one by one.
    pub fn begin_fast_run(
        &mut self,
        state: &State,
        primitive: Primitive,
        vertices: &[Vertex],
        counts: &[u16],
        device: [f32; 2],
    ) -> FastPass {
        self.fast_pending = None;
        let run = !counts.is_empty();
        let count = match primitive {
            Primitive::Triangles
            | Primitive::Quads
            | Primitive::TriangleStrip
            | Primitive::TriangleFan
                if run =>
            {
                vertices.len()
            }
            Primitive::Triangles => vertices.len() / 3 * 3,
            Primitive::Quads => vertices.len() / 4 * 4,
            Primitive::TriangleStrip | Primitive::TriangleFan if vertices.len() >= 3 => {
                vertices.len()
            }
            Primitive::TriangleStrip | Primitive::TriangleFan => 0,
            Primitive::Lines | Primitive::LineStrip | Primitive::Points => {
                if !run {
                    self.stats.fast_fallback_draws += 1;
                    self.stats.fast_fallback_vertices += vertices.len() as u64;
                }
                return FastPass::Exact;
            }
        };
        let vertices = &vertices[..count];
        let Some((first, rest)) = vertices.split_first() else {
            return FastPass::Done(0);
        };
        self.draw.update(state, first, rest, &mut self.stats);
        let culling = self.draw.viewport.culling;
        let draws = counts.len().max(1) as u64;
        if culling == 3 {
            self.stats.fast_culled_draws += draws;
            return FastPass::Done(0);
        }
        // The draws of a run count as they are drawn one by one.
        let fallback = |stats: &mut Statistics| {
            if !run {
                stats.fast_fallback_draws += 1;
                stats.fast_fallback_vertices += count as u64;
            }
        };
        let Some(mut plan) = self.fast_geometry(device) else {
            fallback(&mut self.stats);
            return FastPass::Exact;
        };
        plan.side_ratio = self.draw.side_ratio();
        let positions = self.draw.fast_positions_routine();

        // The positions alone.
        // Every group is written before it is read, so the scratch only grows.
        let groups = count.div_ceil(prepare::LANES);
        let mut scratch = std::mem::take(&mut self.fast_points);
        if scratch.len() < groups {
            scratch.resize(groups, prepare::FastGroup::default());
        }
        let points = &mut scratch[..groups];
        if !positions(&mut self.draw, state, &plan, vertices, points) {
            self.fast_points = scratch;
            fallback(&mut self.stats);
            return FastPass::Exact;
        }

        // The triangles kept, those the exact transform takes, and those dropped.
        let mut kept = std::mem::take(&mut self.fast_kept);
        kept.clear();
        let mut handed = std::mem::take(&mut self.fast_exact);
        handed.clear();
        let shape = FastDraws {
            primitive,
            count,
            counts,
        };
        let triangles = shape.triangles();
        let points = &*points;
        if prepare::FastGroup::outside_all(points) == 0 {
            // The corners of the triangles for the exact transform, copied once all are sorted
            // so that the loop over the triangles stays small.
            let mut corners = std::mem::take(&mut self.fast_exact_corners);
            corners.clear();
            sort_triangles(shape, points, &plan, culling, &mut kept, &mut corners);
            // The exact transform's triangles are drawn after the rest of their draw, so a draw
            // of which it takes some but not all goes to it whole when that could show.
            if !corners.is_empty() && (run || !kept.is_empty() && ordered(state)) {
                self.fast_exact_corners = corners;
                self.fast_points = scratch;
                self.fast_kept = kept;
                self.fast_exact = handed;
                fallback(&mut self.stats);
                return FastPass::Exact;
            }
            for &[i, j, k] in &corners {
                let [i, j, k] = [i, j, k].map(|corner| corner as usize);
                handed.extend_from_slice(&[vertices[i], vertices[j], vertices[k]]);
            }
            self.fast_exact_corners = corners;
        }
        // Otherwise every vertex is outside one plane, and so is every triangle.
        if run {
            for &count in counts {
                self.count(primitive, usize::from(count));
            }
        } else {
            self.count(primitive, count);
        }
        self.stats.fast_draws += draws;
        self.stats.fast_vertices += count as u64;
        let dropped = (triangles - kept.len() - handed.len() / 3) as u64;
        self.stats.fast_dropped_triangles += dropped;
        let pending = !kept.is_empty() || !handed.is_empty();
        let every = kept.len() == triangles
            && counts.iter().all(|&count| {
                let count = usize::from(count);
                match primitive {
                    Primitive::Triangles => count.is_multiple_of(3),
                    Primitive::Quads => count.is_multiple_of(4),
                    _ => count >= 3,
                }
            });
        self.fast_points = scratch;
        self.fast_kept = kept;
        self.fast_exact = handed;
        if !pending {
            return FastPass::Done(count);
        }
        self.fast_pending = Some(PendingFast { plan, count, every });
        FastPass::Pending(count)
    }

    /// The second pass of [`Self::emit_fast`], for the draw [`Self::begin_fast`] just found
    /// [`FastPass::Pending`], given the same `state`, `primitive` and `vertices`: packs the
    /// triangles kept in the layout of `output` (whose device must be the one the first pass
    /// was given), then hands the others to the exact transform. Returns the vertices
    /// transformed.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_fast(
        &mut self,
        state: &State,
        primitive: Primitive,
        vertices: &[Vertex],
        output: FastOutput,
        vertex_bytes: &mut Vec<u8>,
        index_bytes: &mut Vec<u8>,
        mut exact: impl FnMut(&mut Vec<u8>, &mut Vec<u8>, ShapeRef<'_>),
    ) -> usize {
        let PendingFast {
            mut plan,
            count,
            every,
        } = self
            .fast_pending
            .take()
            .expect("finish_fast follows a pending begin_fast");
        let vertices = &vertices[..count];
        self.draw.fast_outputs(&mut plan, output);
        let attributes = self
            .draw
            .fast_attributes_routine(self.draw.fast_normals(plan.channels));
        let groups = count.div_ceil(prepare::LANES);
        let points = &self.fast_points[..groups];
        let kept = std::mem::take(&mut self.fast_kept);
        let handed = std::mem::take(&mut self.fast_exact);

        // The vertices of the triangles kept, each packed once and in draw order: `alive` marks
        // them, a mask per group of the first pass, and unless every vertex is kept, `slots`
        // gives each its place among them.
        let mut alive = std::mem::take(&mut self.fast_alive);
        let mut slots = std::mem::take(&mut self.fast_slots);
        alive.clear();
        if !kept.is_empty() {
            const WHOLE: u8 = (1 << prepare::LANES) - 1;
            let packed_count = if every {
                alive.resize(groups, WHOLE);
                alive[groups - 1] = WHOLE >> (groups * prepare::LANES - count);
                count
            } else {
                alive.resize(groups, 0);
                for &corner in kept.as_flattened() {
                    let corner = corner as usize;
                    alive[corner / prepare::LANES] |= 1 << (corner % prepare::LANES);
                }
                alive.iter().map(|mask| mask.count_ones() as usize).sum()
            };
            self.stats.fast_packed_vertices += packed_count as u64;
            // A triangle list's vertices are its triangles' corners in order, so it needs no
            // places.
            if !every && primitive != Primitive::Triangles {
                if slots.len() < count {
                    slots.resize(count, 0);
                }
                let mut place = 0;
                for (group, &mask) in alive.iter().enumerate() {
                    let mut mask = mask;
                    while mask != 0 {
                        let lane = mask.trailing_zeros() as usize;
                        mask &= mask - 1;
                        slots[group * prepare::LANES + lane] = place;
                        place += 1;
                    }
                }
            }
            let place = |corner: u32| {
                if every {
                    corner
                } else {
                    slots[corner as usize]
                }
            };
            let stride = output.stride();
            if primitive == Primitive::Triangles || output.indexed {
                let base = (vertex_bytes.len() / stride) as u32;
                vertex_bytes.reserve(packed_count * stride);
                attributes(
                    &mut self.draw,
                    state,
                    &plan,
                    vertices,
                    points,
                    &alive,
                    vertex_bytes,
                );
                if primitive != Primitive::Triangles {
                    index_bytes.reserve(kept.len() * 3 * size_of::<u32>());
                    for triangle in &kept {
                        let corners = triangle.map(|corner| (base + place(corner)).to_le_bytes());
                        index_bytes.extend_from_slice(corners.as_flattened());
                    }
                }
            } else {
                self.fast_vertices.clear();
                self.fast_vertices.reserve(packed_count * stride);
                attributes(
                    &mut self.draw,
                    state,
                    &plan,
                    vertices,
                    points,
                    &alive,
                    &mut self.fast_vertices,
                );
                let packed = &self.fast_vertices;
                vertex_bytes.reserve(kept.len() * 3 * stride);
                for &corner in kept.as_flattened() {
                    let at = place(corner) as usize * stride;
                    vertex_bytes.extend_from_slice(&packed[at..at + stride]);
                }
            }
        }
        self.fast_kept = kept;
        self.fast_alive = alive;
        self.fast_slots = slots;
        if !handed.is_empty() {
            // The triangles keep their corner order, so a list of them winds and culls as they
            // did.
            self.stats.fast_exact_triangles += (handed.len() / 3) as u64;
            self.emit(
                state,
                Primitive::Triangles,
                &handed,
                None,
                Some(output.device),
                |shape| exact(vertex_bytes, index_bytes, shape),
            );
        }
        self.fast_exact = handed;
        count
    }

    /// The fast transform's projection to a device of `device` EFB pixels for the draw just
    /// updated, as [`DrawTransform::fast_geometry`] works it out, kept while the registers it
    /// comes from stay the same.
    fn fast_geometry(&mut self, device: [f32; 2]) -> Option<prepare::FastPlan> {
        let key = (
            [self.draw.xf_regs_version, self.draw.bp_version],
            device.map(f32::to_bits),
        );
        if !self.draw.recompute
            && let Some((versions, size, plan)) = self.fast_geometry
            && (versions, size) == key
        {
            self.stats.fast_plan_reuses += 1;
            return plan;
        }
        let plan = self.draw.fast_geometry(device);
        self.fast_geometry = Some((key.0, key.1, plan));
        plan
    }

    /// Work out each draw's setup afresh rather than keep what the draw before worked out
    /// while the registers it comes from are unchanged; for tests comparing the two.
    pub fn set_setup_reuse(&mut self, reuse: bool) {
        self.draw.recompute = !reuse;
    }

    fn emit(
        &mut self,
        state: &State,
        primitive: Primitive,
        vertices: &[Vertex],
        horizontal: Option<HorizontalMapping>,
        device: Option<[f32; 2]>,
        mut emit: impl FnMut(ShapeRef<'_>),
    ) {
        let Some((first, rest)) = vertices.split_first() else {
            return;
        };
        self.draw.update(state, first, rest, &mut self.stats);
        self.count(primitive, vertices.len());
        let draw = &mut self.draw;
        let mut projection = draw.projection;
        let mut viewport = draw.viewport;
        viewport.device = device;
        if let Some(mapping) = horizontal {
            projection[0] *= mapping.clip_scale;
            projection[1] *= mapping.clip_scale;
            viewport.scale[0] *= mapping.viewport_scale;
            viewport.origin[0] = (viewport.origin[0] - viewport.offset[0]) * mapping.viewport_scale
                + mapping.viewport_shift;
            viewport.offset[0] = 0.0;
        }
        // Inactive interpolants are not kept zero in the slots: readers take the active ones,
        // and clipping zeroes the rest of its own copies.
        let prepare = draw.block_routine();
        let count = vertices.len();
        let needed = count.min(BLOCK) + 2;
        if self.slots.len() < needed {
            self.slots.resize(needed, Prepared::default());
        }
        let slots = &mut self.slots[..];
        let clip_scratch = &mut self.clip_scratch;
        let stats = &mut self.stats;
        let mut prepare = |vertices: &[Vertex], slots: &mut [Prepared]| {
            let groups = vertices.len().div_ceil(prepare::LANES);
            stats.blocks += 1;
            stats.lane_groups += groups as u64;
            stats.spare_lanes += (groups * prepare::LANES - vertices.len()) as u64;
            if device.is_some() {
                stats.device_vertices += vertices.len() as u64;
            }
            prepare(draw, state, projection, &viewport, vertices, slots);
        };
        // Vertices are prepared a block at a time, then assembled into primitives. Strips, fans
        // and line strips carry the vertices they still need to the start of the slots.
        match primitive {
            Primitive::Triangles => {
                for block in vertices[..count / 3 * 3].chunks(BLOCK) {
                    let slots = &mut slots[..block.len()];
                    prepare(block, slots);
                    for [a, b, c] in slots.as_chunks::<3>().0 {
                        viewport.triangle([a, b, c], clip_scratch, &mut emit);
                    }
                }
            }
            Primitive::Quads => {
                for block in vertices[..count / 4 * 4].chunks(BLOCK) {
                    let slots = &mut slots[..block.len()];
                    prepare(block, slots);
                    for [a, b, c, d] in slots.as_chunks::<4>().0 {
                        viewport.triangle([a, b, c], clip_scratch, &mut emit);
                        viewport.triangle([a, c, d], clip_scratch, &mut emit);
                    }
                }
            }
            Primitive::TriangleStrip if count >= 2 => {
                // `start` is the index in the draw of the vertex in the first slot.
                let [mut start, mut filled] = [0, 0];
                while start + filled < count {
                    if filled > 2 {
                        slots.copy_within(filled - 2..filled, 0);
                        start += filled - 2;
                        filled = 2;
                    }
                    let next = (count - start - filled).min(BLOCK);
                    let from = start + filled;
                    prepare(
                        &vertices[from..from + next],
                        &mut slots[filled..filled + next],
                    );
                    for j in filled.max(2)..filled + next {
                        let [a, b, c] = [&slots[j - 2], &slots[j - 1], &slots[j]];
                        if (start + j - 2) & 1 == 0 {
                            viewport.triangle([a, b, c], clip_scratch, &mut emit);
                        } else {
                            viewport.triangle([a, c, b], clip_scratch, &mut emit);
                        }
                    }
                    filled += next;
                }
            }
            Primitive::TriangleFan if count >= 2 => {
                // The first slot keeps the draw's first vertex.
                let [mut done, mut filled] = [0, 0];
                while done < count {
                    if filled > 2 {
                        slots[1] = slots[filled - 1];
                        filled = 2;
                    }
                    let next = (count - done).min(BLOCK);
                    prepare(
                        &vertices[done..done + next],
                        &mut slots[filled..filled + next],
                    );
                    for j in filled.max(2)..filled + next {
                        viewport.triangle(
                            [&slots[0], &slots[j - 1], &slots[j]],
                            clip_scratch,
                            &mut emit,
                        );
                    }
                    filled += next;
                    done += next;
                }
            }
            Primitive::TriangleStrip | Primitive::TriangleFan => {}
            Primitive::Lines => {
                for block in vertices[..count / 2 * 2].chunks(BLOCK) {
                    let slots = &mut slots[..block.len()];
                    prepare(block, slots);
                    for [a, b] in slots.as_chunks::<2>().0 {
                        viewport.line(a, b, &mut emit);
                    }
                }
            }
            Primitive::LineStrip => {
                let [mut done, mut filled] = [0, 0];
                while done < count {
                    if filled > 1 {
                        slots[0] = slots[filled - 1];
                        filled = 1;
                    }
                    let next = (count - done).min(BLOCK);
                    prepare(
                        &vertices[done..done + next],
                        &mut slots[filled..filled + next],
                    );
                    for j in filled.max(1)..filled + next {
                        viewport.line(&slots[j - 1], &slots[j], &mut emit);
                    }
                    filled += next;
                    done += next;
                }
            }
            Primitive::Points => {
                for block in vertices.chunks(BLOCK) {
                    let slots = &mut slots[..block.len()];
                    prepare(block, slots);
                    for slot in &*slots {
                        if slot.valid && slot.outside == 0 {
                            emit(ShapeRef::Point(viewport.point(slot)));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
impl TransformCache {
    /// The vertices of its draw the last fast draw packed, in order.
    fn fast_packed(&self) -> Vec<usize> {
        let lanes = prepare::LANES;
        self.fast_alive
            .iter()
            .enumerate()
            .flat_map(|(group, &mask)| {
                (0..lanes)
                    .filter(move |lane| mask & (1 << lane) != 0)
                    .map(move |lane| group * lanes + lane)
            })
            .collect()
    }

    /// Every vertex of a draw as prepared, for comparing the transform per vertex.
    fn prepared(&mut self, state: &State, vertices: &[Vertex]) -> Vec<reference::PreparedValues> {
        let Some((first, rest)) = vertices.split_first() else {
            return Vec::new();
        };
        self.draw.update(state, first, rest, &mut self.stats);
        let draw = &mut self.draw;
        let viewport = draw.viewport;
        let mut slots = vec![Prepared::default(); vertices.len()];
        draw.block_routine()(
            draw,
            state,
            draw.projection,
            &viewport,
            vertices,
            &mut slots,
        );
        slots
            .iter()
            .map(|slot| {
                reference::PreparedValues::new(
                    slot.valid,
                    slot.source,
                    slot.outside,
                    slot.vertex.clip,
                    slot.screen,
                    &slot.vertex.colours[..viewport.channel_count],
                    &slot.vertex.textures[..viewport.tex_count],
                )
            })
            .collect()
    }
}

/// Emits shapes with the optional presentation mapping from 04c §2.3.
pub fn emit_shapes_mapped(
    state: &State,
    primitive: Primitive,
    vertices: &[Vertex],
    horizontal: Option<HorizontalMapping>,
    emit: impl FnMut(ShapeRef<'_>),
) {
    TransformCache::default().emit_shapes_mapped(state, primitive, vertices, horizontal, emit);
}

fn float(state: &State, address: u16) -> f32 {
    f32::from_bits(state.xf(address))
}

fn vector<const N: usize>(state: &State, start: u16) -> [f32; N] {
    std::array::from_fn(|i| float(state, start + i as u16))
}

fn load_matrix<const N: usize>(state: &State, base: u16, index: u8) -> [[f32; N]; 3] {
    let start = usize::from(index) * N;
    let banks = state.xf_banks();
    let bank = match base {
        0x000 => banks[0],
        0x400 => banks[1],
        0x500 => banks[2],
        _ => &[],
    };
    if bank.len() == 256 {
        std::array::from_fn(|row| {
            std::array::from_fn(|column| f32::from_bits(bank[(start + N * row + column) & 0xff]))
        })
    } else {
        std::array::from_fn(|row| {
            std::array::from_fn(|column| {
                let idx = (start + N * row + column) & 0xff;
                f32::from_bits(bank.get(idx).copied().unwrap_or(0))
            })
        })
    }
}

/// The version stamps of the 64-word quarters holding the words [`load_matrix`] reads for the
/// matrix at `index` of the XF bank at `base`. Every change to a quarter gives it a stamp no
/// other change has, so equal stamps mean the matrix is unchanged.
fn matrix_stamps<const N: usize>(state: &State, base: u16, index: u8) -> [u64; 2] {
    let bank = match base {
        0x000 => 1,
        0x400 => 2,
        _ => 3,
    };
    let quarters = &state.quarter_versions()[bank];
    let start = usize::from(index) * N;
    [start, start + 3 * N - 1].map(|word| quarters[(word & 0xff) >> 6])
}

struct MatrixCache<const N: usize> {
    index: u8,
    rows: [[f32; N]; 3],
    varying: bool,
    /// The [`matrix_stamps`] of `index` when `rows` were loaded for a draw; none before the
    /// first load and after a reload for a single vertex.
    stamps: Option<[u64; 2]>,
}

impl<const N: usize> Default for MatrixCache<N> {
    fn default() -> Self {
        Self {
            index: 0,
            rows: [[0.0; N]; 3],
            varying: false,
            stamps: None,
        }
    }
}

impl<const N: usize> MatrixCache<N> {
    fn new(state: &State, base: u16, index: u8, used: bool, varying: bool) -> Self {
        Self {
            index,
            rows: if used {
                load_matrix(state, base, index)
            } else {
                [[0.0; N]; 3]
            },
            varying,
            stamps: None,
        }
    }

    /// Whether `rows` already hold the matrix at `index` whose quarters have `stamps`.
    fn holds(&self, index: u8, stamps: [u64; 2]) -> bool {
        self.index == index && self.stamps == Some(stamps)
    }

    fn set(&mut self, index: u8, rows: [[f32; N]; 3], stamps: [u64; 2]) {
        self.index = index;
        self.rows = rows;
        self.stamps = Some(stamps);
    }

    fn rows(&mut self, state: &State, base: u16, index: u8) -> &[[f32; N]; 3] {
        if self.varying && self.index != index {
            self.reload(state, base, index);
        }
        &self.rows
    }

    #[cold]
    fn reload(&mut self, state: &State, base: u16, index: u8) {
        self.index = index;
        self.rows = load_matrix(state, base, index);
        self.stamps = None;
    }
}

// Decoded vertices use draw-constant indices for streams omitted by the VCD.
// Direct callers and replay packets can supply explicit indices regardless.
fn varying_matrices(first: &Vertex, rest: &[Vertex], layout: u32, tex_count: usize) -> (bool, u8) {
    let mut position = layout & 1 != 0;
    let enabled = (1u16 << tex_count).wrapping_sub(1) as u8;
    let mut textures = (layout >> 1) as u8 & enabled;
    if !position || textures != enabled {
        let first_pos = first.position_matrix;
        let first_tex = u64::from_ne_bytes(first.texture_matrices);
        let mut pos_diff = 0u8;
        let mut tex_diff = 0u64;
        for vertex in rest {
            pos_diff |= first_pos ^ vertex.position_matrix;
            tex_diff |= first_tex ^ u64::from_ne_bytes(vertex.texture_matrices);
        }
        position |= pos_diff & 63 != 0;
        if textures != enabled {
            for (i, changes) in tex_diff.to_ne_bytes()[..tex_count].iter().enumerate() {
                textures |= u8::from(changes & 63 != 0) << i;
            }
        }
    }
    (position, textures)
}

fn matrix4(matrix: &[[f32; 4]; 3], input: [f32; 4], stq: bool) -> [f32; 3] {
    let row =
        |[a, b, c, d]: [f32; 4]| 0.0 + a * input[0] + b * input[1] + c * input[2] + d * input[3];
    let &[s, t, q] = matrix;
    [row(s), row(t), if stq { row(q) } else { 1.0 }]
}

fn project_clip([x, y, z]: [f32; 3], [a, b, c, d, e, f]: [f32; 6], orthographic: bool) -> [f32; 4] {
    if orthographic {
        [a * x + b, c * y + d, e * z + f, 1.0]
    } else {
        [a * x + b * z, c * y + d * z, e * z + f, -z]
    }
}

/// The position the GPU rasterises for a projected `[x, y, z, w]` on a device of `width` by
/// `height` EFB pixels: x and y snapped to sixteenths of a pixel, scaled to normalised device
/// coordinates, and everything multiplied back by w so that the GPU's divide restores them.
#[inline(always)]
pub fn device_position([x, y, z, w]: [f32; 4], width: f32, height: f32) -> [f32; 4] {
    let fixed = |v: f32| (v * 16.0).round() / 16.0;
    [
        (fixed(x) * 2.0 / width - 1.0) * w,
        (1.0 - fixed(y) * 2.0 / height) * w,
        z / 16_777_215.0 * w,
        w,
    ]
}

/// Tests whether the GPU can transform this draw without having to interpolate
/// clip-space attributes or snap any vertices introduced by clipping.
pub fn inside_clip_volume(state: &State, vertices: &[Vertex]) -> bool {
    let Some(first) = vertices.first() else {
        return false;
    };
    let projection = vector(state, 0x1020);
    let orthographic = state.xf(0x1026) & 1 != 0;
    let mut matrix = MatrixCache::new(state, 0, first.position_matrix & 63, true, true);
    vertices.iter().all(|v| {
        let rows = matrix.rows(state, 0, v.position_matrix & 63);
        let [x, y, z] = v.position;
        let [x, y, z, w] = project_clip(
            matrix4(rows, [x, y, z, 1.0], true),
            projection,
            orthographic,
        );
        w.is_finite() && w >= 1e-6 && x.abs() <= w && y.abs() <= w && z >= -w && z <= 0.0
    })
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline(always)]
fn normalise(v: [f32; 3]) -> [f32; 3] {
    let length = dot(v, v).sqrt();
    if length.is_finite() && length > 0.0 {
        [v[0] / length, v[1] / length, v[2] / length]
    } else {
        [0.0; 3]
    }
}

struct DrawTransform {
    cp_version: u64,
    xf_pos_version: u64,
    xf_norm_version: u64,
    xf_post_version: u64,
    xf_lights_version: u64,
    xf_regs_version: u64,
    bp_version: u64,
    layout: u32,
    projection: [f32; 6],
    orthographic: bool,
    viewport: Viewport,
    position_matrix: MatrixCache<4>,
    normal_matrix: MatrixCache<3>,
    lit_normals: bool,
    /// The CP and XF register words the channels were built from ([`channel_key`]).
    channel_key: Option<[u32; 10]>,
    channels: [Channel; 2],
    light_mask: u8,
    lights_loaded_mask: u8,
    /// The stamps of the two quarters of the light bank (lights 0-3 and 4-7) when the lights
    /// in `lights_loaded_mask` were loaded.
    light_stamps: [u64; 2],
    lights: [Option<Light>; 8],
    /// The XF register words the generators were built from ([`texgen_key`]).
    texgen_key: Option<[u32; 18]>,
    generators: [TexGen; 8],
    has_emboss: bool,
    tex_matrix: [MatrixCache<4>; 8],
    texture_inputs: Option<[RegularTex; 8]>,
    next_source: usize,
    /// The per-vertex work of the channels and of the general texture-coordinate path, kept
    /// with the setup they come from, for [`Statistics`].
    channel_work: VertexWork,
    generator_work: VertexWork,
    /// The draw-constant matrix indices (position, then each texture coordinate's) of the
    /// last update whose draw used no per-vertex matrix index, while what that update set up
    /// for them stands; none otherwise.
    constant_setup: Option<[u8; 9]>,
    /// Whether every update sets everything up afresh ([`TransformCache::set_setup_reuse`]).
    recompute: bool,
}

impl Default for DrawTransform {
    fn default() -> Self {
        Self {
            cp_version: 0,
            xf_pos_version: 0,
            xf_norm_version: 0,
            xf_post_version: 0,
            xf_lights_version: 0,
            xf_regs_version: 0,
            bp_version: 0,
            layout: 0,
            projection: [0.0; 6],
            orthographic: false,
            viewport: Viewport::default(),
            position_matrix: MatrixCache::default(),
            normal_matrix: MatrixCache::default(),
            lit_normals: false,
            channel_key: None,
            channels: [Channel::default(); 2],
            light_mask: 0,
            lights_loaded_mask: 0,
            light_stamps: [0; 2],
            lights: std::array::from_fn(|_| None),
            texgen_key: None,
            generators: std::array::from_fn(|_| TexGen::default()),
            has_emboss: false,
            tex_matrix: std::array::from_fn(|_| MatrixCache::default()),
            texture_inputs: None,
            next_source: 1,
            channel_work: VertexWork::default(),
            generator_work: VertexWork::default(),
            constant_setup: None,
            recompute: false,
        }
    }
}

impl DrawTransform {
    /// The per-vertex work of the draw just updated.
    fn work(&self) -> VertexWork {
        let mut work = self.channel_work;
        work.normal = self.lit_normals;
        let tex_count = self.viewport.tex_count;
        if let Some(inputs) = &self.texture_inputs {
            for input in &inputs[..tex_count] {
                match input {
                    RegularTex::Transform { .. } => work.regular_coords += 1,
                    RegularTex::Reuse(_) => work.reused_coords += 1,
                }
            }
            work.dual_coords = self.generator_work.dual_coords;
        } else {
            let generators = self.generator_work;
            work.matrix_coords = generators.matrix_coords;
            work.emboss_coords = generators.emboss_coords;
            work.colour_coords = generators.colour_coords;
            work.zero_coords = generators.zero_coords;
            work.dual_coords = generators.dual_coords;
        }
        work
    }

    /// The fast transform's projection to a device of `[width, height]` EFB pixels for the
    /// draw just updated, with no colours or coordinates yet ([`Self::fast_outputs`]), or none
    /// when the GPU's depth clip planes cannot stand in for the draw's: its depth range reaches
    /// outside the device's, or its viewport or projection is not finite. It comes from the
    /// XF registers and the BP scissor offset alone.
    fn fast_geometry(&self, [width, height]: [f32; 2]) -> Option<prepare::FastPlan> {
        const DEPTH: f32 = 16_777_215.0;
        let Viewport {
            scale,
            origin,
            offset,
            ..
        } = self.viewport;
        // `device_position` of the viewport projection, as an affine function of clip x, y, z
        // and w: device x = clip x * ax + w * bx, and so on.
        let ax = 2.0 * scale[0] / width;
        let bx = 2.0 * (origin[0] - offset[0]) / width - 1.0;
        let ay = -2.0 * scale[1] / height;
        let by = 1.0 - 2.0 * (origin[1] - offset[1]) / height;
        let az = scale[2] / DEPTH;
        let bz = origin[2] / DEPTH;
        // GX clips at -w <= z <= 0, where the device depth over w is `near` and `far`; the
        // device clips its depth over w to [0, 1]. Triangles reaching past GX's near plane
        // always take the exact transform; unless the far planes are the same, so do those
        // reaching past GX's far plane, and the draw takes the fast transform only when GX's
        // planes are inside the device's.
        let [near, far] = [bz - az, bz];
        let close = |a: f32, b: f32| (a - b).abs() <= 1e-6;
        let same_planes =
            (close(near, 0.0) && close(far, 1.0)) || (close(near, 1.0) && close(far, 0.0));
        let inside = near.min(far) >= -1e-6 && near.max(far) <= 1.0 + 1e-6;
        if !same_planes && !inside {
            return None;
        }
        let [a, b, c, d, e, f] = self.projection;
        // The projection to clip space composed with that viewport function, in the same form:
        // w is 1 for an orthographic projection and -z for a perspective one.
        let device = if self.orthographic {
            [
                ax * a,
                ax * b + bx,
                ay * c,
                ay * d + by,
                az * e,
                az * f + bz,
            ]
        } else {
            [
                ax * a,
                ax * b - bx,
                ay * c,
                ay * d - by,
                az * e - bz,
                az * f,
            ]
        };
        if !device.iter().chain(&self.projection).all(|v| v.is_finite()) {
            return None;
        }
        Some(prepare::FastPlan {
            device,
            projection: self.projection,
            exact_planes: prepare::EYE_PLANE
                | prepare::NEAR_PLANE
                | if same_planes { 0 } else { prepare::FAR_PLANE },
            side_ratio: f32::INFINITY,
            rasters: 0,
            coords: 0,
            channels: 0,
            textures: 0,
        })
    }

    /// The [`prepare::FastPlan::side_ratio`] of the draw just updated: none when w is the same
    /// everywhere or no colour differs between vertices.
    fn side_ratio(&self) -> f32 {
        let varied = !self.orthographic
            && self.channels[..self.viewport.channel_count]
                .iter()
                .any(|channel| !matches!(channel, Channel::Constant(_)));
        if varied {
            prepare::SIDE_RATIO
        } else {
            f32::INFINITY
        }
    }

    /// Completes `plan` ([`Self::fast_geometry`]) with the colours and coordinates of
    /// `output` and those they read, for the draw just updated.
    fn fast_outputs(&self, plan: &mut prepare::FastPlan, output: FastOutput) {
        let Viewport {
            channel_count,
            tex_count,
            ..
        } = self.viewport;
        // The channels and coordinates worked out: those carried, and those they read.
        let all = |count: usize| ((1u16 << count) - 1) as u8;
        let mut textures = output.coords & all(tex_count);
        let mut channels = output.rasters & 3;
        if let Some(inputs) = &self.texture_inputs {
            for t in (0..tex_count).rev() {
                if textures & (1 << t) != 0
                    && let RegularTex::Reuse(previous) = inputs[t]
                {
                    textures |= 1 << previous;
                }
            }
        } else {
            for t in (0..tex_count).rev() {
                if textures & (1 << t) == 0 {
                    continue;
                }
                match self.generators[t].source {
                    TexSource::Bump { source, .. } if source < t => textures |= 1 << source,
                    TexSource::Colour(channel) => channels |= 1 << channel,
                    TexSource::Matrix { row: 2, .. } => channels |= 1,
                    _ => {}
                }
            }
        }
        plan.rasters = output.rasters & 3;
        plan.coords = output.coords;
        plan.channels = channels & all(channel_count);
        plan.textures = textures;
    }

    /// Whether a lit channel among `channels` reads the transformed normal.
    fn fast_normals(&self, channels: u8) -> bool {
        self.lit_normals
            && self.channels.iter().enumerate().any(|(i, channel)| {
                channels & (1 << i) != 0
                    && matches!(channel, Channel::Lit(lit) if lit.controls.iter().any(|control| {
                        control.lights != 0
                            && (matches!(control.diffuse, 1 | 2) || control.attenuation == 1)
                    }))
            })
    }

    /// Whether a texture matrix of a matrix-sourced coordinate varies per vertex in this draw.
    fn varying_textures(&self) -> bool {
        self.generators[..self.viewport.tex_count]
            .iter()
            .zip(&self.tex_matrix)
            .any(|(generator, matrix)| {
                matches!(generator.source, TexSource::Matrix { .. }) && matrix.varying
            })
    }

    fn update(&mut self, state: &State, first: &Vertex, rest: &[Vertex], stats: &mut Statistics) {
        let versions = state.bank_versions();
        let cp_changed = self.cp_version != versions[0];
        let xf_pos_changed = self.xf_pos_version != versions[1];
        let xf_norm_changed = self.xf_norm_version != versions[2];
        let xf_post_changed = self.xf_post_version != versions[3];
        let xf_lights_changed = self.xf_lights_version != versions[4];
        let xf_regs_changed = self.xf_regs_version != versions[5];
        let bp_changed = self.bp_version != versions[6];
        let registers_changed = cp_changed
            || xf_pos_changed
            || xf_norm_changed
            || xf_post_changed
            || xf_lights_changed
            || xf_regs_changed
            || bp_changed;
        if registers_changed {
            stats.register_updates += 1;
        }

        if cp_changed {
            self.layout = state.cp(0x50);
        }
        // The channels are rebuilt only when the words they come from change.
        let channel_key = (cp_changed || xf_regs_changed).then(|| channel_key(state, self.layout));
        if let Some(key) = channel_key
            && self.channel_key != Some(key)
        {
            self.channel_key = Some(key);
            let channel_count = (state.xf(0x1009) & 3).min(2) as usize;
            self.viewport.channel_count = channel_count;
            stats.channel_rebuilds += 1;
            let mut light_mask = 0u8;
            let mut needs_normal = false;
            let mut work = VertexWork::default();
            for (i, channel) in self.channels[..channel_count].iter_mut().enumerate() {
                *channel = Channel::new(state, self.layout, i);
                match channel {
                    Channel::Constant(_) => work.constant_channels += 1,
                    Channel::Vertex | Channel::VertexRgb(_) | Channel::VertexAlpha(_) => {
                        work.vertex_channels += 1;
                    }
                    Channel::Lit(channel) => {
                        work.lit_channels += 1;
                        work.light_evaluations += channel.light_evaluations();
                    }
                }
                if let Channel::Lit(channel) = channel {
                    for control in channel.controls {
                        light_mask |= control.lights;
                        needs_normal |= control.lights != 0
                            && (matches!(control.diffuse, 1 | 2) || control.attenuation == 1);
                    }
                }
            }
            self.channel_work = work;
            self.light_mask = light_mask;
            self.lit_normals = self.layout & (3 << 11) != 0 && needs_normal;
        }
        if xf_regs_changed {
            self.viewport.tex_count = (state.xf(0x103f) & 15).min(8) as usize;
            self.projection = vector(state, 0x1020);
            self.orthographic = state.xf(0x1026) & 1 != 0;
            self.viewport.scale = vector(state, 0x101a);
            self.viewport.origin = vector(state, 0x101d);
        }
        if bp_changed {
            let scissor = state.bp(0x59);
            self.viewport.offset = [
                2.0 * (scissor & 0x3ff) as f32,
                2.0 * ((scissor >> 10) & 0x3ff) as f32,
            ];
            self.viewport.culling = (state.bp(0) >> 14) & 3;
        }
        if xf_lights_changed {
            // Lights 0-3 and 4-7 each fill one quarter of the bank.
            let stamps = &state.quarter_versions()[4];
            for (quarter, loaded) in self.light_stamps.iter_mut().enumerate() {
                if *loaded != stamps[quarter] {
                    *loaded = stamps[quarter];
                    self.lights_loaded_mask &= !(0x0f << (4 * quarter));
                }
            }
        }
        let mut missing_lights = self.light_mask & !self.lights_loaded_mask;
        if missing_lights != 0 {
            while missing_lights != 0 {
                let i = missing_lights.trailing_zeros() as usize;
                missing_lights &= missing_lights - 1;
                self.lights[i] = Some(Light::new(state, i as u16));
                stats.light_loads += 1;
            }
            self.lights_loaded_mask |= self.light_mask;
        }
        // The generators are rebuilt when the registers they come from change, when a dual
        // transform's post-transform matrices may have changed, or when an emboss light may
        // have moved.
        let texgen_key = xf_regs_changed.then(|| texgen_key(state));
        let texgen_regs_changed = texgen_key.is_some() && texgen_key != self.texgen_key;
        if texgen_regs_changed
            || (xf_post_changed && self.generator_work.dual_coords != 0)
            || (xf_lights_changed && self.has_emboss)
        {
            if texgen_regs_changed {
                self.texgen_key = texgen_key;
            }
            stats.texgen_rebuilds += 1;
            let dual = state.xf(0x1012) & 1 != 0;
            let tex_count = self.viewport.tex_count;
            let mut has_emboss = false;
            let mut work = VertexWork::default();
            for (i, generator) in self.generators[..tex_count].iter_mut().enumerate() {
                let tex_gen = TexGen::new(state, i, dual);
                has_emboss |= matches!(tex_gen.source, TexSource::Bump { .. });
                match tex_gen.source {
                    TexSource::Matrix { .. } => work.matrix_coords += 1,
                    TexSource::Bump { .. } => work.emboss_coords += 1,
                    TexSource::Colour(_) => work.colour_coords += 1,
                    TexSource::Zero => work.zero_coords += 1,
                }
                work.dual_coords += u8::from(tex_gen.dual.is_some());
                *generator = tex_gen;
            }
            self.generator_work = work;
            self.has_emboss = has_emboss;
        }
        self.cp_version = versions[0];
        self.xf_pos_version = versions[1];
        self.xf_norm_version = versions[2];
        self.xf_post_version = versions[3];
        self.xf_lights_version = versions[4];
        self.xf_regs_version = versions[5];
        self.bp_version = versions[6];

        let tex_count = self.viewport.tex_count;
        let (position_varies, textures_vary) =
            varying_matrices(first, rest, self.layout, tex_count);
        // With the registers unchanged, a draw whose matrix indices are all draw-constant and
        // those of the draw before finds its matrices and texture inputs as that draw left them:
        // only a draw with varying indices reloads a matrix while it is drawn.
        let constant_setup = (!position_varies && textures_vary == 0).then(|| {
            let mut indices = [first.position_matrix & 63; 9];
            for (index, matrix) in indices[1..].iter_mut().zip(first.texture_matrices) {
                *index = matrix & 63;
            }
            indices
        });
        if !registers_changed
            && !self.recompute
            && constant_setup.is_some()
            && constant_setup == self.constant_setup
        {
            stats.setup_reuses += 1;
            self.next_source = 1;
            return;
        }
        self.constant_setup = constant_setup;
        self.texture_inputs = RegularTex::plan(&self.generators[..tex_count], first, textures_vary);
        // A matrix is loaded again only when the quarters of its bank holding it changed.
        let index = first.position_matrix & 63;
        let stamps = matrix_stamps::<4>(state, 0, index);
        if !self.position_matrix.holds(index, stamps) {
            self.position_matrix
                .set(index, load_matrix(state, 0, index), stamps);
            stats.matrix_loads += 1;
        }
        self.position_matrix.varying = position_varies;

        if self.lit_normals || self.has_emboss {
            let norm_index = index & 31;
            let stamps = matrix_stamps::<3>(state, 0x400, norm_index);
            if !self.normal_matrix.holds(norm_index, stamps) {
                self.normal_matrix
                    .set(norm_index, load_matrix(state, 0x400, norm_index), stamps);
                stats.matrix_loads += 1;
            }
            self.normal_matrix.varying = position_varies;
        }

        for i in 0..tex_count {
            if matches!(self.generators[i].source, TexSource::Matrix { .. }) {
                let tex_index = first.texture_matrices[i] & 63;
                let stamps = matrix_stamps::<4>(state, 0, tex_index);
                if !self.tex_matrix[i].holds(tex_index, stamps) {
                    let rows = if tex_index == index {
                        self.position_matrix.rows
                    } else {
                        load_matrix(state, 0, tex_index)
                    };
                    self.tex_matrix[i].set(tex_index, rows, stamps);
                    stats.matrix_loads += 1;
                }
                self.tex_matrix[i].varying = textures_vary & (1 << i) != 0;
            }
        }
        self.next_source = 1;
    }
}

/// The words [`Channel::new`] and the lit normals depend on: the vertex colour and normal
/// fields of the vertex layout, then XF registers 0x1009-0x1011 (channel count, ambient and
/// material colours, colour and alpha controls).
fn channel_key(state: &State, layout: u32) -> [u32; 10] {
    std::array::from_fn(|i| match i {
        0 => layout & (0x3f << 11),
        _ => state.xf(0x1008 + i as u16),
    })
}

/// The XF registers [`TexGen::new`] and the coordinate count depend on: the dual transform
/// enable, the coordinate count, and the generator and dual transform controls.
fn texgen_key(state: &State) -> [u32; 18] {
    std::array::from_fn(|i| match i {
        0 => state.xf(0x1012),
        1 => state.xf(0x103f),
        2..10 => state.xf(0x1040 + i as u16 - 2),
        _ => state.xf(0x1050 + i as u16 - 10),
    })
}

#[derive(Clone, Copy)]
enum RegularTex {
    Transform { coordinate: usize, stq: bool },
    Reuse(usize),
}

impl RegularTex {
    fn plan(generators: &[TexGen], first: &Vertex, varying: u8) -> Option<[Self; 8]> {
        let mut inputs = [Self::Reuse(0); 8];
        for (t, generator) in generators.iter().enumerate() {
            let TexSource::Matrix {
                row: row @ 5..=12,
                stq,
                ..
            } = generator.source
            else {
                return None;
            };
            let input = Self::Transform {
                coordinate: (row - 5) as usize,
                stq,
            };
            // These sources always supply 1.0 for the third input, regardless of ABC.
            // Reuse only draw-constant matrix indices and identical post transforms.
            let previous = (varying & (1 << t) == 0)
                .then(|| {
                    generators[..t].iter().enumerate().find(|&(i, other)| {
                        varying & (1 << i) == 0
                            && (first.texture_matrices[i] ^ first.texture_matrices[t]) & 63 == 0
                            && matches!(other.source, TexSource::Matrix {
                                row: other_row, stq: other_stq, ..
                            } if other_row == row && other_stq == stq)
                            && other.dual_key() == generator.dual_key()
                    })
                })
                .flatten();
            inputs[t] = previous.map_or(input, |(i, _)| Self::Reuse(i));
        }
        Some(inputs)
    }
}

#[derive(Clone, Copy)]
enum Channel {
    Constant([f32; 4]),
    Vertex,
    VertexRgb(f32),
    VertexAlpha([f32; 3]),
    Lit(LitChannel),
}

impl Default for Channel {
    fn default() -> Self {
        Self::Constant([0.0; 4])
    }
}

impl Channel {
    fn new(state: &State, layout: u32, i: usize) -> Self {
        let index = i as u16;
        let vertex_colour = layout & (3 << (13 + 2 * i)) != 0;
        let material = state.xf(0x100c + index).to_be_bytes();
        let controls = [
            ChannelControl::new(state.xf(0x100e + index)),
            ChannelControl::new(state.xf(0x1010 + index)),
        ];
        if controls.iter().any(|control| control.enabled) {
            let ambient = state.xf(0x100a + index).to_be_bytes();
            let constant_lit = controls.iter().all(|c| {
                c.lights == 0
                    && (!vertex_colour || (!c.material_vertex && (!c.enabled || !c.ambient_vertex)))
            });
            if constant_lit {
                let mut result = [0.0; 4];
                for (control, components) in controls.iter().zip([0..3, 3..4]) {
                    let mat = if control.material_vertex {
                        [255; 4]
                    } else {
                        material
                    };
                    if !control.enabled {
                        for c in components {
                            result[c] = f32::from(mat[c]);
                        }
                    } else {
                        let amb = if control.ambient_vertex {
                            [255; 4]
                        } else {
                            ambient
                        };
                        for c in components {
                            let i = i32::from(amb[c]);
                            result[c] = ((i32::from(mat[c]) * (i + (i >> 7))) >> 8) as f32;
                        }
                    }
                }
                return Self::Constant(result);
            }
            return Self::Lit(LitChannel {
                vertex_colour,
                material,
                ambient,
                controls,
            });
        }
        let rgb_vertex = controls[0].material_vertex;
        let alpha_vertex = controls[1].material_vertex;
        let [r, g, b, a] = material.map(f32::from);
        if vertex_colour {
            match (rgb_vertex, alpha_vertex) {
                (true, true) => return Self::Vertex,
                (true, false) => return Self::VertexRgb(a),
                (false, true) => return Self::VertexAlpha([r, g, b]),
                (false, false) => {}
            }
        }
        let [r, g, b] = if rgb_vertex { [255.0; 3] } else { [r, g, b] };
        Self::Constant([r, g, b, if alpha_vertex { 255.0 } else { a }])
    }
}

#[derive(Clone, Copy)]
struct LitChannel {
    vertex_colour: bool,
    material: [u8; 4],
    ambient: [u8; 4],
    controls: [ChannelControl; 2],
}

#[derive(Default, Clone, Copy)]
struct ChannelControl {
    material_vertex: bool,
    ambient_vertex: bool,
    enabled: bool,
    lights: u8,
    diffuse: u32,
    attenuation: u32,
}

impl ChannelControl {
    fn new(control: u32) -> Self {
        let enabled = control & 2 != 0;
        Self {
            enabled,
            lights: if enabled {
                ((control >> 2) & 15 | (control >> 7) & 0xf0) as u8
            } else {
                0
            },
            material_vertex: control & 1 != 0,
            ambient_vertex: control & (1 << 6) != 0,
            diffuse: (control >> 7) & 3,
            attenuation: (control >> 9) & 3,
        }
    }
}

impl LitChannel {
    /// Light evaluations per vertex: one per enabled light of each enabled half, or one set
    /// for both halves when they share their light controls.
    fn light_evaluations(&self) -> u8 {
        let [c0, c1] = &self.controls;
        if c0.enabled
            && c1.enabled
            && c0.lights != 0
            && c0.lights == c1.lights
            && c0.diffuse == c1.diffuse
            && c0.attenuation == c1.attenuation
        {
            return c0.lights.count_ones() as u8;
        }
        self.controls
            .iter()
            .filter(|control| control.enabled)
            .map(|control| control.lights.count_ones() as u8)
            .sum()
    }
}

struct Light {
    colour: [f32; 4],
    a: [f32; 3],
    k: [f32; 3],
    position: [f32; 3],
    normalised_position: [f32; 3],
    direction: [f32; 3],
}

impl Light {
    fn new(state: &State, i: u16) -> Self {
        let base = 0x600 + 16 * i;
        let position = vector(state, base + 10);
        Self {
            colour: state.xf(base + 3).to_be_bytes().map(f32::from),
            a: vector(state, base + 4),
            k: vector(state, base + 7),
            position,
            normalised_position: normalise(position),
            direction: vector(state, base + 13),
        }
    }
}

#[derive(Default)]
struct TexGen {
    source: TexSource,
    dual: Option<DualTex>,
}

#[derive(Default)]
enum TexSource {
    Matrix {
        row: u32,
        abc: bool,
        stq: bool,
    },
    Bump {
        source: usize,
        light: [f32; 3],
    },
    Colour(usize),
    #[default]
    Zero,
}

struct DualTex {
    config: u32,
    matrix: [[f32; 4]; 3],
}

impl TexGen {
    fn new(state: &State, i: usize, dual: bool) -> Self {
        let control = state.xf(0x1040 + i as u16);
        let kind = (control >> 4) & 7;
        let source = match kind {
            0 => TexSource::Matrix {
                row: (control >> 7) & 31,
                abc: control & 4 != 0,
                stq: control & 2 != 0,
            },
            1 => TexSource::Bump {
                source: ((control >> 12) & 7) as usize,
                light: vector(state, 0x60a + 16 * ((control >> 15) & 7) as u16),
            },
            2 | 3 => TexSource::Colour((kind - 2) as usize),
            _ => TexSource::Zero,
        };
        let dual = (dual && kind <= 1).then(|| {
            let config = state.xf(0x1050 + i as u16) & 0x13f;
            DualTex {
                config,
                matrix: load_matrix(state, 0x500, (config & 63) as u8),
            }
        });
        Self { source, dual }
    }

    fn dual_key(&self) -> Option<u32> {
        self.dual.as_ref().map(|dual| dual.config)
    }
}

impl ClipVertex {
    /// A copy with the interpolants beyond the active `counts` zero, as a clipped vertex whose
    /// weight is not a number interpolates all of them.
    fn active(&self, [colours, textures]: [usize; 2]) -> Self {
        let mut vertex = *self;
        vertex.colours[colours..].fill([0.0; 4]);
        vertex.textures[textures..].fill([0.0; 3]);
        vertex
    }
}

fn distance(v: &ClipVertex, plane: usize) -> f32 {
    let [x, y, z, w] = v.clip;
    match plane {
        0 => w - 1e-6,
        1 => x + w,
        2 => w - x,
        3 => y + w,
        4 => w - y,
        5 => z + w,
        _ => -z,
    }
}

#[inline(always)]
fn copy_active(dst: &mut ClipVertex, src: &ClipVertex, [colours, textures]: [usize; 2]) {
    dst.clip = src.clip;
    if src.clip[0].is_nan() {
        dst.colours = src.colours;
        dst.textures = src.textures;
    } else {
        dst.colours[..colours].copy_from_slice(&src.colours[..colours]);
        dst.textures[..textures].copy_from_slice(&src.textures[..textures]);
    }
}

#[inline(always)]
fn mix_into(
    dst: &mut ClipVertex,
    a: &ClipVertex,
    b: &ClipVertex,
    t: f32,
    [colours, textures]: [usize; 2],
) {
    for i in 0..4 {
        dst.clip[i] = a.clip[i] + t * (b.clip[i] - a.clip[i]);
    }
    // A NaN weight propagates to every component, even the inactive zero
    // interpolants. Clip x tracks that possibility through subsequent planes.
    if dst.clip[0].is_nan() {
        let na = a.clip[0].is_nan();
        let nb = b.clip[0].is_nan();
        for c in 0..2 {
            let va = if c < colours || na {
                a.colours[c]
            } else {
                [0.0; 4]
            };
            let vb = if c < colours || nb {
                b.colours[c]
            } else {
                [0.0; 4]
            };
            for i in 0..4 {
                dst.colours[c][i] = va[i] + t * (vb[i] - va[i]);
            }
        }
        for c in 0..8 {
            let va = if c < textures || na {
                a.textures[c]
            } else {
                [0.0; 3]
            };
            let vb = if c < textures || nb {
                b.textures[c]
            } else {
                [0.0; 3]
            };
            for i in 0..3 {
                dst.textures[c][i] = va[i] + t * (vb[i] - va[i]);
            }
        }
    } else {
        for c in 0..colours {
            for i in 0..4 {
                dst.colours[c][i] = a.colours[c][i] + t * (b.colours[c][i] - a.colours[c][i]);
            }
        }
        for c in 0..textures {
            for i in 0..3 {
                dst.textures[c][i] = a.textures[c][i] + t * (b.textures[c][i] - a.textures[c][i]);
            }
        }
    }
}

#[inline(always)]
fn interpolate_into(
    dst: &mut ClipVertex,
    a: &ClipVertex,
    b: &ClipVertex,
    da: f32,
    db: f32,
    counts: [usize; 2],
) {
    let t = if (da - db).is_finite() {
        (da / (da - db)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    mix_into(dst, a, b, t, counts);
}

fn mix(a: &ClipVertex, b: &ClipVertex, t: f32, counts: [usize; 2]) -> ClipVertex {
    let mut result = ClipVertex::default();
    mix_into(&mut result, a, b, t, counts);
    result
}

fn clip(
    input: [&ClipVertex; 3],
    first_plane: usize,
    counts: [usize; 2],
    scratch: &mut [[ClipVertex; 10]; 2],
) -> (usize, usize) {
    let mut src_idx = 0usize;
    let mut length = 3usize;
    for (dst, src) in scratch[0][..3].iter_mut().zip(input) {
        copy_active(dst, src, counts);
    }
    let mut dists = [0.0f32; 10];
    for plane in first_plane..7 {
        let dst_idx = src_idx ^ 1;
        let (a, b) = if src_idx == 0 {
            let [s0, s1] = scratch;
            (&*s0, &mut *s1)
        } else {
            let [s0, s1] = scratch;
            (&*s1, &mut *s0)
        };
        let mut any_in = false;
        let mut any_out = false;
        for i in 0..length {
            let d = distance(&a[i], plane);
            dists[i] = d;
            let inside = d >= 0.0;
            any_in |= inside;
            any_out |= !inside;
        }
        if !any_in {
            return (src_idx, 0);
        }
        if !any_out {
            continue;
        }
        let mut output = 0;
        let mut previous = length - 1;
        let mut dp = dists[previous];
        let mut ip = dp >= 0.0;
        for current in 0..length {
            let dc = dists[current];
            let ic = dc >= 0.0;
            if ic {
                if !ip {
                    if output == 10 {
                        return (src_idx, 0);
                    }
                    interpolate_into(&mut b[output], &a[previous], &a[current], dp, dc, counts);
                    output += 1;
                }
                if output == 10 {
                    return (src_idx, 0);
                }
                copy_active(&mut b[output], &a[current], counts);
                output += 1;
            } else if ip {
                if output == 10 {
                    return (src_idx, 0);
                }
                interpolate_into(&mut b[output], &a[previous], &a[current], dp, dc, counts);
                output += 1;
            }
            previous = current;
            dp = dc;
            ip = ic;
        }
        length = output;
        src_idx = dst_idx;
        if length == 0 {
            break;
        }
    }
    (src_idx, length)
}

fn clip_line(a: &ClipVertex, b: &ClipVertex, counts: [usize; 2]) -> Option<[ClipVertex; 2]> {
    let [a, b] = [a.active(counts), b.active(counts)];
    let [a, b] = [&a, &b];
    let mut start: f32 = 0.0;
    let mut end: f32 = 1.0;
    for plane in 0..7 {
        let da = distance(a, plane);
        let db = distance(b, plane);
        if da < 0.0 && db < 0.0 {
            return None;
        }
        if da < 0.0 || db < 0.0 {
            let t = if (da - db).is_finite() {
                (da / (da - db)).clamp(0.0, 1.0)
            } else {
                return None;
            };
            if da < 0.0 {
                start = start.max(t);
            } else {
                end = end.min(t);
            }
        }
    }
    if start > end {
        return None;
    }
    let first = if start == 0.0 {
        *a
    } else {
        mix(a, b, start, counts)
    };
    let second = if end == 1.0 {
        *b
    } else {
        mix(a, b, end, counts)
    };
    Some([first, second])
}

#[derive(Clone, Copy, Default)]
struct Viewport {
    scale: [f32; 3],
    origin: [f32; 3],
    offset: [f32; 2],
    culling: u32,
    channel_count: usize,
    tex_count: usize,
    /// The device width and height in EFB pixels for [`device_position`], when wanted.
    device: Option<[f32; 2]>,
}

impl Viewport {
    fn point<'a>(&self, prepared: &'a Prepared) -> PointRef<'a> {
        PointRef {
            position: prepared.screen,
            device: prepared.device,
            vertex: &prepared.vertex,
            source: prepared.source,
            channel_count: self.channel_count as u8,
            tex_count: self.tex_count as u8,
        }
    }

    fn clipped_point<'a>(&self, vertex: &'a ClipVertex) -> PointRef<'a> {
        let [channel_count, tex_count] = if vertex.clip[0].is_nan() {
            [2, 8]
        } else {
            [self.channel_count as u8, self.tex_count as u8]
        };
        let position = self.project(vertex.clip);
        PointRef {
            position,
            device: self.device.map_or([0.0; 4], |[width, height]| {
                device_position(position, width, height)
            }),
            vertex,
            source: 0,
            channel_count,
            tex_count,
        }
    }

    fn project(&self, clip: [f32; 4]) -> [f32; 4] {
        self.project_with_inverse(clip, 1.0 / clip[3])
    }

    fn project_with_inverse(&self, [x, y, z, w]: [f32; 4], inverse: f32) -> [f32; 4] {
        let mut x = x * inverse * self.scale[0] + self.origin[0] - self.offset[0];
        let mut y = y * inverse * self.scale[1] + self.origin[1] - self.offset[1];
        let mut z = z * inverse * self.scale[2] + self.origin[2];
        if !x.is_finite() {
            x = 0.0;
        }
        if !y.is_finite() {
            y = 0.0;
        }
        if z.is_nan() {
            z = 0.0;
        }
        [x, y, z.clamp(0.0, 16_777_215.0), w]
    }

    fn triangle(
        &self,
        [a, b, c]: [&Prepared; 3],
        scratch: &mut [[ClipVertex; 10]; 2],
        emit: &mut impl FnMut(ShapeRef<'_>),
    ) {
        if !(a.valid && b.valid && c.valid) {
            return;
        }
        let outside = a.outside | b.outside | c.outside;
        if outside == 0 {
            if accept(area([a.screen, b.screen, c.screen]), self.culling) {
                emit(ShapeRef::Triangle([
                    self.point(a),
                    self.point(b),
                    self.point(c),
                ]));
            }
        } else if a.outside & b.outside & c.outside & 1 == 0 {
            self.clipped_triangles([a, b, c], outside, scratch, emit);
        }
    }

    #[cold]
    #[inline(never)]
    fn clipped_triangles(
        &self,
        [a, b, c]: [&Prepared; 3],
        outside: u8,
        scratch: &mut [[ClipVertex; 10]; 2],
        emit: &mut impl FnMut(ShapeRef<'_>),
    ) {
        let before_clip = a.screen[3] > 0.0 && b.screen[3] > 0.0 && c.screen[3] > 0.0;
        let first_plane = if before_clip {
            let first = outside.trailing_zeros() as usize;
            if (a.outside & b.outside & c.outside) & (1u8 << first) != 0 {
                return;
            }
            if !accept(area([a.screen, b.screen, c.screen]), self.culling) {
                return;
            }
            // Only planes containing every vertex can be skipped without changing clip order.
            first
        } else {
            0
        };
        let counts = [self.channel_count, self.tex_count];
        let (buf_idx, length) = clip(
            [&a.vertex, &b.vertex, &c.vertex],
            first_plane,
            counts,
            scratch,
        );
        if length < 3 {
            return;
        }
        let clipped = &scratch[buf_idx];
        let culling = if before_clip { 0 } else { self.culling };
        let p0 = self.clipped_point(&clipped[0]);
        let mut prev = self.clipped_point(&clipped[1]);
        for v in &clipped[2..length] {
            let curr = self.clipped_point(v);
            let points = [p0, prev, curr];
            if accept(area(points.each_ref().map(|v| v.position)), culling) {
                emit(ShapeRef::Triangle(points));
            }
            prev = curr;
        }
    }

    fn line(&self, a: &Prepared, b: &Prepared, emit: &mut impl FnMut(ShapeRef<'_>)) {
        if !(a.valid && b.valid) {
            return;
        }
        if a.outside | b.outside == 0 {
            emit(ShapeRef::Line([self.point(a), self.point(b)]));
        } else if let Some(clipped) =
            clip_line(&a.vertex, &b.vertex, [self.channel_count, self.tex_count])
        {
            emit(ShapeRef::Line(
                clipped.each_ref().map(|v| self.clipped_point(v)),
            ));
        }
    }
}

fn area([[ax, ay, _, _], [bx, by, _, _], [cx, cy, _, _]]: [[f32; 4]; 3]) -> f32 {
    (bx - ax) * (cy - ay) - (by - ay) * (cx - ax)
}

fn accept(area: f32, culling: u32) -> bool {
    if area == 0.0 || !area.is_finite() {
        return false;
    }
    match culling {
        1 => area >= 0.0,
        2 => area <= 0.0,
        3 => false,
        _ => true,
    }
}
