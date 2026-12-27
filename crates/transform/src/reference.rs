//! The transform as it was before draws were prepared in blocks of vertex lanes, kept to check
//! the current transform against it bit for bit.

#![allow(dead_code, clippy::all)]

use alchemii_gx::{Primitive, State, Vertex};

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

#[derive(Default)]
struct Prepared {
    vertex: ClipVertex,
    screen: [f32; 4],
    source: usize,
    outside: u8,
    valid: bool,
}

/// A projected vertex borrowing the interpolants stored by the transform.
#[derive(Clone, Copy, Debug)]
pub struct PointRef<'a> {
    /// Projected x, y, z and clip-space w.
    pub position: [f32; 4],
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
        Point {
            x,
            y,
            z,
            w,
            colours: self.vertex.colours,
            textures: self.vertex.textures,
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

/// Reusable per-renderer transform cache avoiding redundant XF/CP/BP register
/// parsing and vertex slot zeroing across consecutive draws.
pub struct TransformCache {
    draw: DrawTransform,
    slots: [Prepared; 4],
    prev_channel_count: usize,
    prev_tex_count: usize,
}

impl Default for TransformCache {
    fn default() -> Self {
        Self {
            draw: DrawTransform::default(),
            slots: std::array::from_fn(|_| Prepared::default()),
            prev_channel_count: 0,
            prev_tex_count: 0,
        }
    }
}

impl TransformCache {
    /// Emits shapes using cached XF/CP/BP state and vertex slots.
    pub fn emit_shapes_mapped(
        &mut self,
        state: &State,
        primitive: Primitive,
        vertices: &[Vertex],
        horizontal: Option<HorizontalMapping>,
        mut emit: impl FnMut(ShapeRef<'_>),
    ) {
        let Some((first, rest)) = vertices.split_first() else {
            return;
        };
        let draw = &mut self.draw;
        draw.update(state, first, rest);
        let mut projection = draw.projection;
        let mut viewport = draw.viewport;
        if let Some(mapping) = horizontal {
            projection[0] *= mapping.clip_scale;
            projection[1] *= mapping.clip_scale;
            viewport.scale[0] *= mapping.viewport_scale;
            viewport.origin[0] = (viewport.origin[0] - viewport.offset[0]) * mapping.viewport_scale
                + mapping.viewport_shift;
            viewport.offset[0] = 0.0;
        }
        // Keep inactive interpolants zeroed for the clipper whenever active counts shrink.
        let slots = &mut self.slots;
        if viewport.channel_count < self.prev_channel_count {
            for slot in slots.iter_mut() {
                for c in viewport.channel_count..self.prev_channel_count {
                    slot.vertex.colours[c] = [0.0; 4];
                }
            }
        }
        if viewport.tex_count < self.prev_tex_count {
            for slot in slots.iter_mut() {
                for t in viewport.tex_count..self.prev_tex_count {
                    slot.vertex.textures[t] = [0.0; 3];
                }
            }
        }
        self.prev_channel_count = viewport.channel_count;
        self.prev_tex_count = viewport.tex_count;

        match primitive {
            Primitive::Triangles => {
                for group in vertices.as_chunks::<3>().0 {
                    for (vertex, slot) in group.iter().zip(slots.iter_mut()) {
                        draw.prepare(state, projection, &viewport, vertex, slot);
                    }
                    viewport.triangle([&slots[0], &slots[1], &slots[2]], &mut emit);
                }
            }
            Primitive::Quads => {
                for group in vertices.as_chunks::<4>().0 {
                    for (vertex, slot) in group.iter().zip(slots.iter_mut()) {
                        draw.prepare(state, projection, &viewport, vertex, slot);
                    }
                    let [a, b, c, d] = slots;
                    viewport.triangle([a, b, c], &mut emit);
                    viewport.triangle([a, c, d], &mut emit);
                }
            }
            Primitive::TriangleStrip => {
                if let Some(([first, second], rest)) = vertices.split_first_chunk::<2>() {
                    let [mut a, mut b, mut c] = [0, 1, 2];
                    draw.prepare(state, projection, &viewport, first, &mut slots[a]);
                    draw.prepare(state, projection, &viewport, second, &mut slots[b]);
                    for (i, vertex) in rest.iter().enumerate() {
                        draw.prepare(state, projection, &viewport, vertex, &mut slots[c]);
                        if i & 1 == 0 {
                            viewport.triangle([&slots[a], &slots[b], &slots[c]], &mut emit);
                        } else {
                            viewport.triangle([&slots[a], &slots[c], &slots[b]], &mut emit);
                        }
                        [a, b, c] = [b, c, a];
                    }
                }
            }
            Primitive::TriangleFan => {
                if let Some(([first, second], rest)) = vertices.split_first_chunk::<2>() {
                    let [mut previous, mut current] = [1, 2];
                    draw.prepare(state, projection, &viewport, first, &mut slots[0]);
                    draw.prepare(state, projection, &viewport, second, &mut slots[previous]);
                    for vertex in rest {
                        draw.prepare(state, projection, &viewport, vertex, &mut slots[current]);
                        viewport
                            .triangle([&slots[0], &slots[previous], &slots[current]], &mut emit);
                        [previous, current] = [current, previous];
                    }
                }
            }
            Primitive::Lines => {
                for [a, b] in vertices.as_chunks::<2>().0 {
                    draw.prepare(state, projection, &viewport, a, &mut slots[0]);
                    draw.prepare(state, projection, &viewport, b, &mut slots[1]);
                    viewport.line(&slots[0], &slots[1], &mut emit);
                }
            }
            Primitive::LineStrip => {
                slots[0].valid = false;
                let [mut previous, mut current] = [0, 1];
                for vertex in vertices {
                    draw.prepare(state, projection, &viewport, vertex, &mut slots[current]);
                    viewport.line(&slots[previous], &slots[current], &mut emit);
                    [previous, current] = [current, previous];
                }
            }
            Primitive::Points => {
                for vertex in vertices {
                    let slot = &mut slots[0];
                    draw.prepare(state, projection, &viewport, vertex, slot);
                    if slot.valid && slot.outside == 0 {
                        emit(ShapeRef::Point(viewport.point(slot)));
                    }
                }
            }
        }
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

struct MatrixCache<const N: usize> {
    index: u8,
    rows: [[f32; N]; 3],
    varying: bool,
}

impl<const N: usize> Default for MatrixCache<N> {
    fn default() -> Self {
        Self {
            index: 0,
            rows: [[0.0; N]; 3],
            varying: false,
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
        }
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

fn matrix3(matrix: &[[f32; 3]; 3], input: [f32; 3]) -> [f32; 3] {
    matrix.map(|[a, b, c]| 0.0 + a * input[0] + b * input[1] + c * input[2])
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
    pos_valid: bool,
    norm_valid: bool,
    tex_valid: u8,
    lit_normals: bool,
    channels: [Channel; 2],
    light_mask: u8,
    lights_loaded_mask: u8,
    lights: [Option<Light>; 8],
    generators: [TexGen; 8],
    has_emboss: bool,
    tex_matrix: [MatrixCache<4>; 8],
    regular: Option<[[f32; 3]; 8]>,
    texture_inputs: Option<[RegularTex; 8]>,
    next_source: usize,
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
            pos_valid: false,
            norm_valid: false,
            tex_valid: 0,
            lit_normals: false,
            channels: [Channel::default(); 2],
            light_mask: 0,
            lights_loaded_mask: 0,
            lights: std::array::from_fn(|_| None),
            generators: std::array::from_fn(|_| TexGen::default()),
            has_emboss: false,
            tex_matrix: std::array::from_fn(|_| MatrixCache::default()),
            regular: None,
            texture_inputs: None,
            next_source: 1,
        }
    }
}

impl DrawTransform {
    fn update(&mut self, state: &State, first: &Vertex, rest: &[Vertex]) {
        let versions = state.bank_versions();
        let cp_changed = self.cp_version != versions[0];
        let xf_pos_changed = self.xf_pos_version != versions[1];
        let xf_norm_changed = self.xf_norm_version != versions[2];
        let xf_post_changed = self.xf_post_version != versions[3];
        let xf_lights_changed = self.xf_lights_version != versions[4];
        let xf_regs_changed = self.xf_regs_version != versions[5];
        let bp_changed = self.bp_version != versions[6];

        if cp_changed {
            self.layout = state.cp(0x50);
        }
        if cp_changed || xf_regs_changed {
            let channel_count = (state.xf(0x1009) & 3).min(2) as usize;
            self.viewport.channel_count = channel_count;
            let mut light_mask = 0u8;
            let mut needs_normal = false;
            for (i, channel) in self.channels[..channel_count].iter_mut().enumerate() {
                *channel = Channel::new(state, self.layout, i);
                if let Channel::Lit(channel) = channel {
                    for control in channel.controls {
                        light_mask |= control.lights;
                        needs_normal |= control.lights != 0
                            && (matches!(control.diffuse, 1 | 2) || control.attenuation == 1);
                    }
                }
            }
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
            self.lights_loaded_mask = 0;
        }
        let mut missing_lights = self.light_mask & !self.lights_loaded_mask;
        if missing_lights != 0 {
            while missing_lights != 0 {
                let i = missing_lights.trailing_zeros() as usize;
                missing_lights &= missing_lights - 1;
                self.lights[i] = Some(Light::new(state, i as u16));
            }
            self.lights_loaded_mask |= self.light_mask;
        }
        if xf_regs_changed || xf_post_changed || (xf_lights_changed && self.has_emboss) {
            let dual = state.xf(0x1012) & 1 != 0;
            let tex_count = self.viewport.tex_count;
            let mut has_emboss = false;
            for (i, generator) in self.generators[..tex_count].iter_mut().enumerate() {
                let tex_gen = TexGen::new(state, i, dual);
                has_emboss |= matches!(tex_gen.source, TexSource::Bump { .. });
                *generator = tex_gen;
            }
            self.has_emboss = has_emboss;
        }
        if xf_pos_changed {
            self.pos_valid = false;
            self.tex_valid = 0;
        }
        if xf_norm_changed {
            self.norm_valid = false;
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
        self.texture_inputs = RegularTex::plan(&self.generators[..tex_count], first, textures_vary);
        let index = first.position_matrix & 63;
        if !self.pos_valid || self.position_matrix.index != index {
            self.position_matrix.index = index;
            self.position_matrix.rows = load_matrix(state, 0, index);
            self.pos_valid = true;
        }
        self.position_matrix.varying = position_varies;

        if self.lit_normals || self.has_emboss {
            let norm_index = index & 31;
            if !self.norm_valid || self.normal_matrix.index != norm_index {
                self.normal_matrix.index = norm_index;
                self.normal_matrix.rows = load_matrix(state, 0x400, norm_index);
                self.norm_valid = true;
            }
            self.normal_matrix.varying = position_varies;
        }

        for i in 0..tex_count {
            if matches!(self.generators[i].source, TexSource::Matrix { .. }) {
                let tex_index = first.texture_matrices[i] & 63;
                if (self.tex_valid & (1 << i)) == 0 || self.tex_matrix[i].index != tex_index {
                    self.tex_matrix[i].index = tex_index;
                    self.tex_matrix[i].rows = if tex_index == index {
                        self.position_matrix.rows
                    } else {
                        load_matrix(state, 0, tex_index)
                    };
                    self.tex_valid |= 1 << i;
                }
                self.tex_matrix[i].varying = textures_vary & (1 << i) != 0;
            }
        }
        self.regular = self.has_emboss.then_some([[0.0; 3]; 8]);
        self.next_source = 1;
    }

    fn prepare(
        &mut self,
        state: &State,
        projection: [f32; 6],
        viewport: &Viewport,
        vertex: &Vertex,
        out: &mut Prepared,
    ) {
        out.source = self.next_source;
        self.next_source += 1;
        let index = vertex.position_matrix & 63;
        let matrix = self.position_matrix.rows(state, 0, index);
        let position = matrix4(
            matrix,
            [
                vertex.position[0],
                vertex.position[1],
                vertex.position[2],
                1.0,
            ],
            true,
        );
        let clip = project_clip(position, projection, self.orthographic);
        let [clip_x, clip_y, clip_z, clip_w] = clip;
        out.valid =
            clip_x.is_finite() & clip_y.is_finite() & clip_z.is_finite() & clip_w.is_finite();
        if !out.valid {
            return;
        }
        out.vertex.clip = clip;
        let inverse = if self.orthographic {
            1.0
        } else {
            1.0 / clip[3]
        };
        out.screen = viewport.project_with_inverse(clip, inverse);
        let [x, y, z, w] = clip;
        out.outside = u8::from(w - 1e-6 < 0.0)
            | (u8::from(x + w < 0.0) << 1)
            | (u8::from(w - x < 0.0) << 2)
            | (u8::from(y + w < 0.0) << 3)
            | (u8::from(w - y < 0.0) << 4)
            | (u8::from(z + w < 0.0) << 5)
            | (u8::from(-z < 0.0) << 6);
        let normal = if self.lit_normals {
            let matrix = self.normal_matrix.rows(state, 0x400, index % 32);
            normalise(matrix3(matrix, vertex.normals[0]))
        } else {
            [0.0; 3]
        };
        let colours = &mut out.vertex.colours;
        for (i, (colour, channel)) in colours
            .iter_mut()
            .zip(&self.channels[..viewport.channel_count])
            .enumerate()
        {
            *colour = channel.colour(vertex.colours[i], position, normal, &self.lights);
        }
        self.textures(state, vertex, position, colours, &mut out.vertex.textures);
    }

    fn textures(
        &mut self,
        state: &State,
        vertex: &Vertex,
        position: [f32; 3],
        colours: &[[f32; 4]; 2],
        result: &mut [[f32; 3]; 8],
    ) {
        if let Some(inputs) = &self.texture_inputs {
            for (t, ((input, matrix), generator)) in inputs[..self.viewport.tex_count]
                .iter()
                .zip(&mut self.tex_matrix)
                .zip(&self.generators)
                .enumerate()
            {
                result[t] = match *input {
                    RegularTex::Transform { coordinate, stq } => {
                        let [s, t_coord] = vertex.textures[coordinate];
                        let matrix = matrix.rows(state, 0, vertex.texture_matrices[t] & 63);
                        let coordinate = matrix4(matrix, [s, t_coord, 1.0, 1.0], stq);
                        generator.apply_dual(coordinate)
                    }
                    RegularTex::Reuse(previous) => result[previous],
                };
            }
            return;
        }
        self.generated_textures(state, vertex, position, colours, result);
    }

    #[inline(never)]
    fn generated_textures(
        &mut self,
        state: &State,
        vertex: &Vertex,
        position: [f32; 3],
        colours: &[[f32; 4]; 2],
        result: &mut [[f32; 3]; 8],
    ) {
        for (t, (generator, matrix)) in self.generators[..self.viewport.tex_count]
            .iter()
            .zip(&mut self.tex_matrix)
            .enumerate()
        {
            let coordinate = match generator.source {
                TexSource::Matrix { row, abc, stq } => {
                    let [a, b, c] = texture_source(vertex, colours, row);
                    let input = [a, b, if abc { c } else { 1.0 }, 1.0];
                    let matrix = matrix.rows(state, 0, vertex.texture_matrices[t] & 63);
                    matrix4(matrix, input, stq)
                }
                TexSource::Bump { source, light } => {
                    let mut value = if source < t {
                        self.regular
                            .as_ref()
                            .expect("emboss has a regular coordinate buffer")[source]
                    } else {
                        [0.0, 0.0, 1.0]
                    };
                    let l = normalise([
                        light[0] - position[0],
                        light[1] - position[1],
                        light[2] - position[2],
                    ]);
                    let matrix = self
                        .normal_matrix
                        .rows(state, 0x400, vertex.position_matrix & 31);
                    value[0] += dot(l, matrix3(matrix, vertex.normals[1]));
                    value[1] += dot(l, matrix3(matrix, vertex.normals[2]));
                    value
                }
                TexSource::Colour(channel) => {
                    let [r, g, _, _] = colours[channel];
                    [r / 255.0, g / 255.0, 1.0]
                }
                TexSource::Zero => [0.0; 3],
            };
            if let Some(regular) = &mut self.regular {
                regular[t] = coordinate;
            }
            result[t] = generator.apply_dual(coordinate);
        }
    }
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

    fn colour(
        &self,
        vertex: [u8; 4],
        position: [f32; 3],
        normal: [f32; 3],
        lights: &[Option<Light>; 8],
    ) -> [f32; 4] {
        match self {
            Self::Constant(colour) => *colour,
            Self::Vertex => vertex.map(f32::from),
            Self::VertexRgb(a) => [vertex[0].into(), vertex[1].into(), vertex[2].into(), *a],
            Self::VertexAlpha([r, g, b]) => [*r, *g, *b, vertex[3].into()],
            Self::Lit(channel) => channel.colour(vertex, position, normal, lights),
        }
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
    #[inline(never)]
    fn colour(
        &self,
        vertex: [u8; 4],
        position: [f32; 3],
        normal: [f32; 3],
        lights: &[Option<Light>; 8],
    ) -> [f32; 4] {
        #[inline(always)]
        fn apply_sum(amb: u8, sum: f64, mat: u8) -> f32 {
            let real = f64::from(amb) + sum;
            let i = if real.is_nan() {
                0
            } else {
                real.trunc().clamp(0.0, 255.0) as i32
            };
            ((i32::from(mat) * (i + (i >> 7))) >> 8) as f32
        }

        let vertex = if self.vertex_colour { vertex } else { [255; 4] };
        let c0 = &self.controls[0];
        let c1 = &self.controls[1];
        let mat0 = if c0.material_vertex {
            vertex
        } else {
            self.material
        };
        let mat1_a = if c1.material_vertex {
            vertex[3]
        } else {
            self.material[3]
        };

        // Fast shared path when RGB and Alpha use identical light controls.
        if c0.enabled
            && c1.enabled
            && c0.lights != 0
            && c0.lights == c1.lights
            && c0.diffuse == c1.diffuse
            && c0.attenuation == c1.attenuation
        {
            let amb0 = if c0.ambient_vertex {
                vertex
            } else {
                self.ambient
            };
            let amb1_a = if c1.ambient_vertex {
                vertex[3]
            } else {
                self.ambient[3]
            };
            let mut sum0 = 0.0f64;
            let mut sum1 = 0.0f64;
            let mut sum2 = 0.0f64;
            let mut sum3 = 0.0f64;
            let mut mask = c0.lights;
            while mask != 0 {
                let i = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                if let Some(light) = &lights[i] {
                    let (attenuation, diffuse) = light.factors(position, normal, c0);
                    let factor = attenuation * diffuse;
                    sum0 += f64::from(factor * light.colour[0]);
                    sum1 += f64::from(factor * light.colour[1]);
                    sum2 += f64::from(factor * light.colour[2]);
                    sum3 += f64::from(factor * light.colour[3]);
                }
            }
            return [
                apply_sum(amb0[0], sum0, mat0[0]),
                apply_sum(amb0[1], sum1, mat0[1]),
                apply_sum(amb0[2], sum2, mat0[2]),
                apply_sum(amb1_a, sum3, mat1_a),
            ];
        }

        let [r, g, b] = if !c0.enabled {
            [f32::from(mat0[0]), f32::from(mat0[1]), f32::from(mat0[2])]
        } else {
            let amb0 = if c0.ambient_vertex {
                vertex
            } else {
                self.ambient
            };
            let mut mask = c0.lights;
            if mask == 0 {
                let scale = |a: u8, m: u8| {
                    let i = i32::from(a);
                    ((i32::from(m) * (i + (i >> 7))) >> 8) as f32
                };
                [
                    scale(amb0[0], mat0[0]),
                    scale(amb0[1], mat0[1]),
                    scale(amb0[2], mat0[2]),
                ]
            } else {
                let mut sum0 = 0.0f64;
                let mut sum1 = 0.0f64;
                let mut sum2 = 0.0f64;
                while mask != 0 {
                    let i = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    if let Some(light) = &lights[i] {
                        let (attenuation, diffuse) = light.factors(position, normal, c0);
                        let factor = attenuation * diffuse;
                        sum0 += f64::from(factor * light.colour[0]);
                        sum1 += f64::from(factor * light.colour[1]);
                        sum2 += f64::from(factor * light.colour[2]);
                    }
                }
                [
                    apply_sum(amb0[0], sum0, mat0[0]),
                    apply_sum(amb0[1], sum1, mat0[1]),
                    apply_sum(amb0[2], sum2, mat0[2]),
                ]
            }
        };

        let a = if !c1.enabled {
            f32::from(mat1_a)
        } else {
            let amb1_a = if c1.ambient_vertex {
                vertex[3]
            } else {
                self.ambient[3]
            };
            let mut mask = c1.lights;
            if mask == 0 {
                let i = i32::from(amb1_a);
                ((i32::from(mat1_a) * (i + (i >> 7))) >> 8) as f32
            } else {
                let mut sum3 = 0.0f64;
                while mask != 0 {
                    let i = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    if let Some(light) = &lights[i] {
                        let (attenuation, diffuse) = light.factors(position, normal, c1);
                        let factor = attenuation * diffuse;
                        sum3 += f64::from(factor * light.colour[3]);
                    }
                }
                apply_sum(amb1_a, sum3, mat1_a)
            }
        };

        [r, g, b, a]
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

    #[inline]
    fn factors(
        &self,
        position: [f32; 3],
        normal: [f32; 3],
        control: &ChannelControl,
    ) -> (f32, f32) {
        if control.attenuation & 1 == 0 {
            let diffuse = match control.diffuse {
                0 => return (1.0, 1.0),
                1 | 2 => {
                    let delta = [
                        self.position[0] - position[0],
                        self.position[1] - position[1],
                        self.position[2] - position[2],
                    ];
                    let ndotl = dot(normal, normalise(delta));
                    if control.diffuse == 2 {
                        ndotl.max(0.0)
                    } else {
                        ndotl
                    }
                }
                _ => return (1.0, 0.0),
            };
            return (1.0, diffuse);
        }
        let (l, d_opt) = if control.attenuation == 1 {
            (self.normalised_position, None)
        } else {
            let delta = [
                self.position[0] - position[0],
                self.position[1] - position[1],
                self.position[2] - position[2],
            ];
            let d = dot(delta, delta).sqrt();
            let l = if d.is_finite() && d > 0.0 {
                [delta[0] / d, delta[1] / d, delta[2] / d]
            } else {
                [0.0; 3]
            };
            (l, Some(d))
        };
        let ndotl = if control.attenuation == 1 || matches!(control.diffuse, 1 | 2) {
            dot(normal, l)
        } else {
            0.0
        };
        let diffuse = match control.diffuse {
            0 => 1.0,
            1 => ndotl,
            2 => ndotl.max(0.0),
            _ => 0.0,
        };
        let [k0, k1, k2] = self.k;
        let (c, denominator) = if control.attenuation == 1 {
            let c = if ndotl >= 0.0 {
                dot(normal, self.direction).max(0.0)
            } else {
                0.0
            };
            (c, k0 + k1 * c + k2 * c * c)
        } else {
            let c = dot(l, self.direction).max(0.0);
            let d = d_opt.unwrap();
            (c, k0 + k1 * d + k2 * d * d)
        };
        let [a0, a1, a2] = self.a;
        let numerator = (a0 + a1 * c + a2 * c * c).max(0.0);
        let attenuation = if denominator == 0.0 {
            0.0
        } else {
            numerator / denominator
        };
        (attenuation, diffuse)
    }
}

fn texture_source(vertex: &Vertex, colours: &[[f32; 4]; 2], row: u32) -> [f32; 3] {
    match row {
        0 => vertex.position,
        1 => vertex.normals[0],
        2 => [colours[0][0], colours[0][1], colours[0][2]],
        3 => vertex.normals[1],
        4 => vertex.normals[2],
        5..=12 => {
            let texture = vertex.textures[(row - 5) as usize];
            [texture[0], texture[1], 1.0]
        }
        _ => [0.0; 3],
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

    fn apply_dual(&self, coordinate: [f32; 3]) -> [f32; 3] {
        if let Some(dual) = &self.dual {
            let [a, b, c] = if dual.config & (1 << 8) != 0 {
                normalise(coordinate)
            } else {
                coordinate
            };
            matrix4(&dual.matrix, [a, b, c, 1.0], true)
        } else {
            coordinate
        }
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

fn interpolate(a: &ClipVertex, b: &ClipVertex, da: f32, db: f32, counts: [usize; 2]) -> ClipVertex {
    let t = if (da - db).is_finite() {
        (da / (da - db)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    mix(a, b, t, counts)
}

fn mix(a: &ClipVertex, b: &ClipVertex, t: f32, counts: [usize; 2]) -> ClipVertex {
    let mut result = ClipVertex::default();
    for i in 0..4 {
        result.clip[i] = a.clip[i] + t * (b.clip[i] - a.clip[i]);
    }
    // A NaN weight propagates to every component, even the inactive zero
    // interpolants. Clip x tracks that possibility through subsequent planes.
    let [colours, textures] = if result.clip[0].is_nan() {
        [2, 8]
    } else {
        counts
    };
    for c in 0..colours {
        for i in 0..4 {
            result.colours[c][i] = a.colours[c][i] + t * (b.colours[c][i] - a.colours[c][i]);
        }
    }
    for c in 0..textures {
        for i in 0..3 {
            result.textures[c][i] = a.textures[c][i] + t * (b.textures[c][i] - a.textures[c][i]);
        }
    }
    result
}

fn push_clip(buffer: &mut [ClipVertex; 10], length: &mut usize, vertex: ClipVertex) -> bool {
    if *length == buffer.len() {
        return false;
    }
    buffer[*length] = vertex;
    *length += 1;
    true
}

fn clip(
    input: [&ClipVertex; 3],
    first_plane: usize,
    counts: [usize; 2],
) -> ([ClipVertex; 10], usize) {
    let mut buffers = [[ClipVertex::default(); 10]; 2];
    let [mut a, mut b] = buffers.each_mut();
    let mut length = input.len();
    for (dst, src) in a.iter_mut().zip(input) {
        *dst = *src;
    }
    for plane in first_plane..7 {
        let mut output = 0;
        let mut previous = length - 1;
        for current in 0..length {
            let dp = distance(&a[previous], plane);
            let dc = distance(&a[current], plane);
            let ip = dp >= 0.0;
            let ic = dc >= 0.0;
            if ic {
                if !ip
                    && !push_clip(
                        b,
                        &mut output,
                        interpolate(&a[previous], &a[current], dp, dc, counts),
                    )
                {
                    return (*a, 0);
                }
                if !push_clip(b, &mut output, a[current]) {
                    return (*a, 0);
                }
            } else if ip
                && !push_clip(
                    b,
                    &mut output,
                    interpolate(&a[previous], &a[current], dp, dc, counts),
                )
            {
                return (*a, 0);
            }
            previous = current;
        }
        length = output;
        std::mem::swap(&mut a, &mut b);
        if length == 0 {
            break;
        }
    }
    (*a, length)
}

fn clip_line(a: &ClipVertex, b: &ClipVertex, counts: [usize; 2]) -> Option<[ClipVertex; 2]> {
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
}

impl Viewport {
    fn point<'a>(&self, prepared: &'a Prepared) -> PointRef<'a> {
        PointRef {
            position: prepared.screen,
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
        PointRef {
            position: self.project(vertex.clip),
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

    fn triangle(&self, [a, b, c]: [&Prepared; 3], emit: &mut impl FnMut(ShapeRef<'_>)) {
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
        } else {
            self.clipped_triangles([a, b, c], outside, emit);
        }
    }

    #[cold]
    #[inline(never)]
    fn clipped_triangles(
        &self,
        [a, b, c]: [&Prepared; 3],
        outside: u8,
        emit: &mut impl FnMut(ShapeRef<'_>),
    ) {
        let before_clip = a.screen[3] > 0.0 && b.screen[3] > 0.0 && c.screen[3] > 0.0;
        let first_plane = if before_clip {
            if !accept(area([a.screen, b.screen, c.screen]), self.culling) {
                return;
            }
            // Only planes containing every vertex can be skipped without changing clip order.
            outside.trailing_zeros() as usize
        } else {
            0
        };
        let counts = [self.channel_count, self.tex_count];
        let (clipped, length) = clip([&a.vertex, &b.vertex, &c.vertex], first_plane, counts);
        let culling = if before_clip { 0 } else { self.culling };
        for i in 1..length.saturating_sub(1) {
            let points = [&clipped[0], &clipped[i], &clipped[i + 1]].map(|v| self.clipped_point(v));
            if accept(area(points.each_ref().map(|v| v.position)), culling) {
                emit(ShapeRef::Triangle(points));
            }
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

impl TransformCache {
    /// Prepares every vertex of a draw with its device position, as the packer used to work
    /// it out, for measuring the per-vertex work alone; returns their sum so that the work is
    /// kept.
    pub(crate) fn prepare_only(
        &mut self,
        state: &State,
        vertices: &[Vertex],
        device: [f32; 2],
    ) -> f32 {
        let Some((first, rest)) = vertices.split_first() else {
            return 0.0;
        };
        let draw = &mut self.draw;
        draw.update(state, first, rest);
        let viewport = draw.viewport;
        let slot = &mut self.slots[0];
        let mut sum = 0.0;
        for vertex in vertices {
            draw.prepare(state, draw.projection, &viewport, vertex, slot);
            let position = crate::device_position(slot.screen, device[0], device[1]);
            sum += position[0] + slot.vertex.colours[0][0] + slot.vertex.textures[0][0];
        }
        sum
    }

    /// Every vertex of a draw as prepared, for comparing the transform per vertex.
    pub(crate) fn prepared(&mut self, state: &State, vertices: &[Vertex]) -> Vec<PreparedValues> {
        let Some((first, rest)) = vertices.split_first() else {
            return Vec::new();
        };
        let draw = &mut self.draw;
        draw.update(state, first, rest);
        let viewport = draw.viewport;
        let mut slot = Prepared::default();
        vertices
            .iter()
            .map(|vertex| {
                draw.prepare(state, draw.projection, &viewport, vertex, &mut slot);
                PreparedValues::new(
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

/// A prepared vertex's values as bits (not-a-number as one value); only its validity and number
/// when its position is not finite.
#[derive(Debug, PartialEq)]
pub(crate) struct PreparedValues(Vec<u32>);

impl PreparedValues {
    pub(crate) fn new(
        valid: bool,
        source: usize,
        outside: u8,
        clip: [f32; 4],
        screen: [f32; 4],
        colours: &[[f32; 4]],
        textures: &[[f32; 3]],
    ) -> Self {
        let bits = |value: f32| {
            if value.is_nan() {
                u32::MAX
            } else {
                value.to_bits()
            }
        };
        let mut values = vec![u32::from(valid), source as u32];
        if valid {
            values.push(u32::from(outside));
            values.extend(clip.into_iter().chain(screen).map(bits));
            values.extend(colours.as_flattened().iter().copied().map(bits));
            values.extend(textures.as_flattened().iter().copied().map(bits));
        }
        Self(values)
    }
}
