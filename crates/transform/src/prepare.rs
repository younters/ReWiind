//! Preparing a block of a draw's vertices before its primitives are assembled: transform,
//! projection, lighting and texture coordinates, [`LANES`] vertices at a time. Every choice
//! that is constant for the draw (projection kind, normals, matrix-index mode, channel and
//! texture-generator kinds, light controls) is made once per draw or per group of lanes, outside
//! the per-vertex arithmetic, and every lane does exactly the scalar operations the vertex
//! would get on its own.

use alchemii_gx::{State, Vertex};

use crate::lanes::{
    self, F, Mask, Matrix3, Matrix4, V3, and, dot_with, matrix3_with, matrix4_with, normalise,
    normalise_with,
};
use crate::{
    Channel, ChannelControl, DrawTransform, Light, LitChannel, MatrixCache, Prepared, RegularTex,
    TexGen, TexSource, Viewport,
};

/// Vertices prepared together: four `f32` lanes fill a 128-bit vector register.
pub(crate) const LANES: usize = 4;

type Lanes = F<LANES>;

/// Prepares a block of vertices into the slots of the same length; chosen once per draw for its
/// projection and its normals.
pub(crate) type PrepareBlock =
    fn(&mut DrawTransform, &State, [f32; 6], &Viewport, &[Vertex], &mut [Prepared]);

#[inline(always)]
fn zero() -> Lanes {
    F::splat(0.0)
}

#[inline(always)]
fn one() -> Lanes {
    F::splat(1.0)
}

/// The rows of `cache` for each lane: the draw's rows when its index is constant for the draw,
/// else each vertex's own. Only draws whose routine was chosen `VARYING` can have the latter.
#[inline(always)]
fn rows<const VARYING: bool, const N: usize>(
    cache: &mut MatrixCache<N>,
    state: &State,
    base: u16,
    index: impl Fn(usize) -> u8,
) -> [[Lanes; N]; 3] {
    if VARYING && cache.varying {
        lanes::gather_matrix(|lane| *cache.rows(state, base, index(lane)))
    } else {
        lanes::splat_matrix(&cache.rows)
    }
}

/// A three-component vertex attribute per lane.
#[inline(always)]
fn attribute(vertices: &[&Vertex; LANES], value: impl Fn(&Vertex) -> [f32; 3]) -> V3<LANES> {
    let values = vertices.map(value);
    let component = |c: usize| F(std::array::from_fn(|lane| values[lane][c]));
    [component(0), component(1), component(2)]
}

/// Two components of a vertex attribute per lane.
#[inline(always)]
fn pair(vertices: &[&Vertex; LANES], value: impl Fn(&Vertex) -> [f32; 2]) -> [Lanes; 2] {
    let values = vertices.map(value);
    let component = |c: usize| F(std::array::from_fn(|lane| values[lane][c]));
    [component(0), component(1)]
}

/// Calls `f` with each slot of `out` (at most [`LANES`]) and its lane, the lane a constant once
/// `f` is inlined.
#[inline(always)]
fn each_lane<T>(out: &mut [T], mut f: impl FnMut(usize, &mut T)) {
    if let [first, rest @ ..] = out {
        f(0, first);
        if let [second, rest @ ..] = rest {
            f(1 % LANES, second);
            if let [third, rest @ ..] = rest {
                f(2 % LANES, third);
                if let [fourth, ..] = rest {
                    f(3 % LANES, fourth);
                }
            }
        }
    }
}

/// Where a group of lanes' texture coordinates go: each vertex's slot, or (for the fast
/// transform) the group's own lanes.
pub(crate) trait Coords {
    /// Writes a three-component value of each lane as coordinate `t`.
    fn store(&mut self, t: usize, value: V3<LANES>);
    /// Coordinate `t` is the same as the earlier coordinate `previous`.
    fn reuse(&mut self, t: usize, previous: usize);
}

impl Coords for [Prepared] {
    #[inline(always)]
    fn store(&mut self, t: usize, value: V3<LANES>) {
        each_lane(self, |lane, slot| {
            slot.vertex.textures[t] = value.map(|value| value.0[lane]);
        });
    }

    #[inline(always)]
    fn reuse(&mut self, t: usize, previous: usize) {
        each_lane(self, |_, slot| {
            slot.vertex.textures[t] = slot.vertex.textures[previous];
        });
    }
}

impl Coords for [V3<LANES>; 8] {
    #[inline(always)]
    fn store(&mut self, t: usize, value: V3<LANES>) {
        self[t] = value;
    }

    #[inline(always)]
    fn reuse(&mut self, t: usize, previous: usize) {
        self[t] = self[previous];
    }
}

#[inline(always)]
fn finite(value: Lanes) -> Mask<LANES> {
    value.test(f32::is_finite)
}

impl DrawTransform {
    /// The block routine for the draw just updated: by its projection, whether it lights
    /// normals, and whether any matrix it uses varies per vertex.
    pub(crate) fn block_routine(&self) -> PrepareBlock {
        let varying = self.position_matrix.varying || self.varying_textures();
        match (self.orthographic, self.lit_normals, varying) {
            (false, false, false) => Self::prepare_block::<false, false, false>,
            (false, true, false) => Self::prepare_block::<false, true, false>,
            (true, false, false) => Self::prepare_block::<true, false, false>,
            (true, true, false) => Self::prepare_block::<true, true, false>,
            (false, false, true) => Self::prepare_block::<false, false, true>,
            (false, true, true) => Self::prepare_block::<false, true, true>,
            (true, false, true) => Self::prepare_block::<true, false, true>,
            (true, true, true) => Self::prepare_block::<true, true, true>,
        }
    }

    fn prepare_block<const ORTHOGRAPHIC: bool, const NORMAL: bool, const VARYING: bool>(
        &mut self,
        state: &State,
        projection: [f32; 6],
        viewport: &Viewport,
        vertices: &[Vertex],
        out: &mut [Prepared],
    ) {
        let (groups, tail) = vertices.as_chunks::<LANES>();
        let (slots, tail_slots) = out.as_chunks_mut::<LANES>();
        for (group, slots) in groups.iter().zip(slots) {
            self.prepare_lanes::<ORTHOGRAPHIC, NORMAL, VARYING>(
                state,
                projection,
                viewport,
                group.each_ref(),
                slots,
            );
        }
        // The spare lanes of the last group repeat its last vertex; their results are dropped.
        if let Some(last) = tail.last() {
            let group = std::array::from_fn(|lane| tail.get(lane).unwrap_or(last));
            self.prepare_lanes::<ORTHOGRAPHIC, NORMAL, VARYING>(
                state, projection, viewport, group, tail_slots,
            );
        }
    }

    /// Prepares up to [`LANES`] vertices into `out`, one slot per vertex.
    #[inline(always)]
    fn prepare_lanes<const ORTHOGRAPHIC: bool, const NORMAL: bool, const VARYING: bool>(
        &mut self,
        state: &State,
        projection: [f32; 6],
        viewport: &Viewport,
        vertices: [&Vertex; LANES],
        out: &mut [Prepared],
    ) {
        let input = attribute(&vertices, |vertex| vertex.position);
        let matrix: Matrix4<LANES> =
            rows::<VARYING, 4>(&mut self.position_matrix, state, 0, |lane| {
                vertices[lane].position_matrix & 63
            });
        let [x, y, z] = input;
        let position = lanes::matrix4(&matrix, [x, y, z, one()], true);

        // The projection to clip space.
        let [x, y, z] = position;
        let [a, b, c, d, e, f] = projection.map(F::splat);
        let clip = if ORTHOGRAPHIC {
            [a * x + b, c * y + d, e * z + f, one()]
        } else {
            [a * x + b * z, c * y + d * z, e * z + f, z.map(|z| -z)]
        };
        let [x, y, z, w] = clip;
        let valid = and(and(finite(x), finite(y)), and(finite(z), finite(w)));

        // The viewport projection.
        let inverse = if ORTHOGRAPHIC { one() } else { one() / w };
        let [scale, origin] = [viewport.scale, viewport.origin].map(|v| v.map(F::splat));
        let offset = viewport.offset.map(F::splat);
        let screen_x = x * inverse * scale[0] + origin[0] - offset[0];
        let screen_x = screen_x.or(finite(screen_x), zero());
        let screen_y = y * inverse * scale[1] + origin[1] - offset[1];
        let screen_y = screen_y.or(finite(screen_y), zero());
        let screen_z = z * inverse * scale[2] + origin[2];
        let screen_z = zero()
            .or(screen_z.test(f32::is_nan), screen_z)
            .map(|z| z.clamp(0.0, 16_777_215.0));

        // The clip planes each vertex is outside of.
        let outside_of = [
            (w - F::splat(1e-6)).test(|v| v < 0.0),
            (x + w).test(|v| v < 0.0),
            (w - x).test(|v| v < 0.0),
            (y + w).test(|v| v < 0.0),
            (w - y).test(|v| v < 0.0),
            (z + w).test(|v| v < 0.0),
            z.map(|z| -z).test(|v| v < 0.0),
        ];

        let normal = if NORMAL {
            let matrix: Matrix3<LANES> =
                rows::<VARYING, 3>(&mut self.normal_matrix, state, 0x400, |lane| {
                    (vertices[lane].position_matrix & 63) % 32
                });
            normalise(lanes::matrix3(
                &matrix,
                attribute(&vertices, |vertex| vertex.normals[0]),
            ))
        } else {
            [zero(); 3]
        };

        let channel_count = viewport.channel_count;
        let mut colours = [[zero(); 4]; 2];
        for (i, (colour, channel)) in colours
            .iter_mut()
            .zip(&self.channels[..channel_count])
            .enumerate()
        {
            let vertex = || {
                let values = vertices.map(|vertex| vertex.colours[i]);
                let component =
                    |c: usize| F(std::array::from_fn(|lane| f32::from(values[lane][c])));
                [component(0), component(1), component(2), component(3)]
            };
            *colour = match channel {
                Channel::Constant(colour) => colour.map(F::splat),
                Channel::Vertex => vertex(),
                Channel::VertexRgb(a) => {
                    let [r, g, b, _] = vertex();
                    [r, g, b, F::splat(*a)]
                }
                Channel::VertexAlpha([r, g, b]) => {
                    [F::splat(*r), F::splat(*g), F::splat(*b), vertex()[3]]
                }
                Channel::Lit(channel) => {
                    channel.colour::<false>(&vertices, i, position, normal, &self.lights)
                }
            };
        }

        let tex_count = viewport.tex_count;
        if self.texture_inputs.is_some() {
            self.regular_textures::<VARYING, false>(state, &vertices, tex_count, u8::MAX, out);
        } else if self.has_emboss {
            self.embossed_textures::<VARYING, false>(
                state,
                &vertices,
                position,
                &colours,
                tex_count,
                u8::MAX,
                out,
            );
        } else {
            self.generated_textures::<VARYING, false, false>(
                state,
                &vertices,
                position,
                &colours,
                tex_count,
                u8::MAX,
                out,
            );
        }

        // The scalar `device_position` per lane.
        let device = viewport.device.map(|[width, height]| {
            let fixed = |v: Lanes| (v * F::splat(16.0)).map(f32::round) / F::splat(16.0);
            let [width, height] = [width, height].map(F::splat);
            [
                (fixed(screen_x) * F::splat(2.0) / width - one()) * w,
                (one() - fixed(screen_y) * F::splat(2.0) / height) * w,
                screen_z / F::splat(16_777_215.0) * w,
                w,
            ]
        });

        let results = Results {
            source: self.next_source,
            valid,
            clip,
            screen: [screen_x, screen_y, screen_z, w],
            device,
            outside_of,
            colours: &colours[..channel_count],
        };
        self.next_source += out.len().min(LANES);
        // Each lane is written with its index known when compiling, so that its values come
        // straight out of their vector registers.
        if let [first, rest @ ..] = out {
            results.store::<0>(first);
            if let [second, rest @ ..] = rest {
                results.store::<{ 1 % LANES }>(second);
                if let [third, rest @ ..] = rest {
                    results.store::<{ 2 % LANES }>(third);
                    if let [fourth, ..] = rest {
                        results.store::<{ 3 % LANES }>(fourth);
                    }
                }
            }
        }
    }

    /// The regular path's coordinates: each a vertex texture coordinate through its matrix,
    /// or an earlier identical one. The fast transform (`FAST`) works out only the coordinates
    /// in `needed`; the exact one passes every coordinate.
    #[inline(always)]
    fn regular_textures<const VARYING: bool, const FAST: bool>(
        &mut self,
        state: &State,
        vertices: &[&Vertex; LANES],
        tex_count: usize,
        needed: u8,
        out: &mut (impl Coords + ?Sized),
    ) {
        let Self {
            texture_inputs: Some(inputs),
            generators,
            tex_matrix,
            ..
        } = self
        else {
            return;
        };
        for (t, ((input, matrix), generator)) in inputs[..tex_count]
            .iter()
            .zip(tex_matrix.iter_mut())
            .zip(&generators[..tex_count])
            .enumerate()
        {
            if FAST && needed & (1 << t) == 0 {
                continue;
            }
            match *input {
                RegularTex::Transform { coordinate, stq } => {
                    let [s, t_coord] = pair(vertices, |vertex| vertex.textures[coordinate]);
                    let matrix: Matrix4<LANES> = rows::<VARYING, 4>(matrix, state, 0, |lane| {
                        vertices[lane].texture_matrices[t] & 63
                    });
                    let coordinate =
                        matrix4_with::<FAST, LANES>(&matrix, [s, t_coord, one(), one()], stq);
                    out.store(t, generator.apply_dual::<FAST>(coordinate));
                }
                RegularTex::Reuse(previous) => out.reuse(t, previous),
            }
        }
    }

    /// [`Self::generated_textures`] for a draw with an emboss coordinate, kept out of line.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn embossed_textures<const VARYING: bool, const FAST: bool>(
        &mut self,
        state: &State,
        vertices: &[&Vertex; LANES],
        position: V3<LANES>,
        colours: &[[Lanes; 4]; 2],
        tex_count: usize,
        needed: u8,
        out: &mut (impl Coords + ?Sized),
    ) {
        self.generated_textures::<VARYING, true, FAST>(
            state, vertices, position, colours, tex_count, needed, out,
        );
    }

    /// The general path's coordinates, from each generator's source; `EMBOSS` when one of
    /// them is an emboss coordinate, which reads an earlier coordinate before its dual
    /// transform. The fast transform (`FAST`) works out only the coordinates in `needed`, which
    /// include every coordinate an emboss coordinate in it reads.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn generated_textures<const VARYING: bool, const EMBOSS: bool, const FAST: bool>(
        &mut self,
        state: &State,
        vertices: &[&Vertex; LANES],
        position: V3<LANES>,
        colours: &[[Lanes; 4]; 2],
        tex_count: usize,
        needed: u8,
        out: &mut (impl Coords + ?Sized),
    ) {
        let Self {
            generators,
            tex_matrix,
            normal_matrix,
            ..
        } = self;
        // The coordinates before their dual transform, which emboss reads.
        let mut regular = [[zero(); 3]; 8];
        for (t, (generator, matrix)) in generators[..tex_count]
            .iter()
            .zip(tex_matrix.iter_mut())
            .enumerate()
        {
            if FAST && needed & (1 << t) == 0 {
                continue;
            }
            let coordinate = match generator.source {
                TexSource::Matrix { row, abc, stq } => {
                    let [a, b, c] = texture_source(vertices, colours, row);
                    let input = [a, b, if abc { c } else { one() }, one()];
                    let matrix: Matrix4<LANES> = rows::<VARYING, 4>(matrix, state, 0, |lane| {
                        vertices[lane].texture_matrices[t] & 63
                    });
                    matrix4_with::<FAST, LANES>(&matrix, input, stq)
                }
                TexSource::Bump { source, light } if EMBOSS => {
                    let mut value = if source < t {
                        regular[source]
                    } else {
                        [zero(), zero(), one()]
                    };
                    let l = normalise_with::<FAST, LANES>([
                        F::splat(light[0]) - position[0],
                        F::splat(light[1]) - position[1],
                        F::splat(light[2]) - position[2],
                    ]);
                    let matrix: Matrix3<LANES> =
                        rows::<VARYING, 3>(normal_matrix, state, 0x400, |lane| {
                            vertices[lane].position_matrix & 31
                        });
                    let binormals = [1, 2].map(|i| attribute(vertices, |vertex| vertex.normals[i]));
                    value[0] = value[0]
                        + dot_with::<FAST, LANES>(
                            l,
                            matrix3_with::<FAST, LANES>(&matrix, binormals[0]),
                        );
                    value[1] = value[1]
                        + dot_with::<FAST, LANES>(
                            l,
                            matrix3_with::<FAST, LANES>(&matrix, binormals[1]),
                        );
                    value
                }
                TexSource::Colour(channel) => {
                    let [r, g, _, _] = colours[channel];
                    [r / F::splat(255.0), g / F::splat(255.0), one()]
                }
                // Without an emboss generator the draw has no bump source.
                TexSource::Bump { .. } | TexSource::Zero => [zero(); 3],
            };
            if EMBOSS {
                regular[t] = coordinate;
            }
            out.store(t, generator.apply_dual::<FAST>(coordinate));
        }
    }
}

/// A group of lanes' results, written to each vertex's slot.
struct Results<'a> {
    source: usize,
    valid: Mask<LANES>,
    clip: [Lanes; 4],
    screen: [Lanes; 4],
    device: Option<[Lanes; 4]>,
    outside_of: [Mask<LANES>; 7],
    colours: &'a [[Lanes; 4]],
}

impl Results<'_> {
    #[inline(always)]
    fn store<const LANE: usize>(&self, slot: &mut Prepared) {
        slot.source = self.source + LANE;
        slot.valid = self.valid.get(LANE);
        slot.vertex.clip = self.clip.map(|value| value.0[LANE]);
        slot.screen = self.screen.map(|value| value.0[LANE]);
        if let Some(device) = &self.device {
            slot.device = device.map(|value| value.0[LANE]);
        }
        let mut outside = 0;
        for (plane, outside_of) in self.outside_of.iter().enumerate() {
            outside |= u8::from(outside_of.get(LANE)) << plane;
        }
        slot.outside = outside;
        for (out, colour) in slot.vertex.colours.iter_mut().zip(self.colours) {
            *out = colour.map(|value| value.0[LANE]);
        }
    }
}

#[inline(always)]
fn texture_source(vertices: &[&Vertex; LANES], colours: &[[Lanes; 4]; 2], row: u32) -> V3<LANES> {
    match row {
        0 => attribute(vertices, |vertex| vertex.position),
        1 => attribute(vertices, |vertex| vertex.normals[0]),
        2 => [colours[0][0], colours[0][1], colours[0][2]],
        3 => attribute(vertices, |vertex| vertex.normals[1]),
        4 => attribute(vertices, |vertex| vertex.normals[2]),
        5..=12 => {
            let coordinate = (row - 5) as usize;
            let [s, t] = pair(vertices, |vertex| vertex.textures[coordinate]);
            [s, t, one()]
        }
        _ => [zero(); 3],
    }
}

impl TexGen {
    #[inline(always)]
    fn apply_dual<const FAST: bool>(&self, coordinate: V3<LANES>) -> V3<LANES> {
        if let Some(dual) = &self.dual {
            let [a, b, c] = if dual.config & (1 << 8) != 0 {
                normalise_with::<FAST, LANES>(coordinate)
            } else {
                coordinate
            };
            matrix4_with::<FAST, LANES>(&lanes::splat_matrix(&dual.matrix), [a, b, c, one()], true)
        } else {
            coordinate
        }
    }
}

/// The lit value of one colour component per lane: the ambient plus the summed light,
/// truncated and clamped, times the material, with the hardware's integer rounding. The
/// saturating conversion truncates, takes not-a-number to zero and infinities to the ends,
/// so clamping its integer is the same as clamping the truncated sum; the form has no branch
/// and stays in vector registers.
#[inline(always)]
fn apply_sums(amb: &[u8; LANES], sum: &[f64; LANES], mat: &[u8; LANES]) -> Lanes {
    F(std::array::from_fn(|lane| {
        let i = ((f64::from(amb[lane]) + sum[lane]) as i32).clamp(0, 255);
        ((i32::from(mat[lane]) * (i + (i >> 7))) >> 8) as f32
    }))
}

/// [`apply_sums`] without light.
#[inline(always)]
fn scale(amb: &[u8; LANES], mat: &[u8; LANES]) -> Lanes {
    F(std::array::from_fn(|lane| {
        let i = i32::from(amb[lane]);
        ((i32::from(mat[lane]) * (i + (i >> 7))) >> 8) as f32
    }))
}

/// Light summed per lane in double precision, one sum per colour component.
type Sums = [[f64; LANES]; 4];

/// A colour's components, each with its value per lane.
type Bytes = [[u8; LANES]; 4];

impl LitChannel {
    /// Lighting for `vertices`' colour channel `i`; `FAST` for the fast transform's forms.
    #[inline(never)]
    pub(crate) fn colour<const FAST: bool>(
        &self,
        vertices: &[&Vertex; LANES],
        i: usize,
        position: V3<LANES>,
        normal: V3<LANES>,
        lights: &[Option<Light>; 8],
    ) -> [Lanes; 4] {
        let vertex: Bytes = if self.vertex_colour {
            let colours = vertices.map(|vertex| vertex.colours[i]);
            let component = |c: usize| std::array::from_fn(|lane| colours[lane][c]);
            [component(0), component(1), component(2), component(3)]
        } else {
            [[255; LANES]; 4]
        };
        let c0 = &self.controls[0];
        let c1 = &self.controls[1];
        let pick = |from_vertex: bool, register: [u8; 4]| -> Bytes {
            if from_vertex {
                vertex
            } else {
                register.map(|value| [value; LANES])
            }
        };
        let mat0 = pick(c0.material_vertex, self.material);
        let mat1 = pick(c1.material_vertex, self.material);
        let amb0 = pick(c0.ambient_vertex, self.ambient);
        let amb1 = pick(c1.ambient_vertex, self.ambient);
        let material = |mat: &[u8; LANES]| F(mat.map(f32::from));

        // Shared path when RGB and alpha use identical light controls.
        if c0.enabled
            && c1.enabled
            && c0.lights != 0
            && c0.lights == c1.lights
            && c0.diffuse == c1.diffuse
            && c0.attenuation == c1.attenuation
        {
            let sums = light_sums::<FAST>(lights, c0, position, normal);
            return [
                apply_sums(&amb0[0], &sums[0], &mat0[0]),
                apply_sums(&amb0[1], &sums[1], &mat0[1]),
                apply_sums(&amb0[2], &sums[2], &mat0[2]),
                apply_sums(&amb1[3], &sums[3], &mat1[3]),
            ];
        }

        let [r, g, b] = if !c0.enabled {
            [material(&mat0[0]), material(&mat0[1]), material(&mat0[2])]
        } else if c0.lights == 0 {
            [
                scale(&amb0[0], &mat0[0]),
                scale(&amb0[1], &mat0[1]),
                scale(&amb0[2], &mat0[2]),
            ]
        } else {
            let sums = light_sums::<FAST>(lights, c0, position, normal);
            [
                apply_sums(&amb0[0], &sums[0], &mat0[0]),
                apply_sums(&amb0[1], &sums[1], &mat0[1]),
                apply_sums(&amb0[2], &sums[2], &mat0[2]),
            ]
        };
        let a = if !c1.enabled {
            material(&mat1[3])
        } else if c1.lights == 0 {
            scale(&amb1[3], &mat1[3])
        } else {
            let sums = light_sums::<FAST>(lights, c1, position, normal);
            apply_sums(&amb1[3], &sums[3], &mat1[3])
        };
        [r, g, b, a]
    }
}

/// The light of `control`'s lights summed in light order, for every colour component. One
/// copy serves every lit channel shape, which keeps it small enough for the compiler to keep
/// each value's four lanes in one vector register.
#[inline(never)]
fn light_sums<const FAST: bool>(
    lights: &[Option<Light>; 8],
    control: &ChannelControl,
    position: V3<LANES>,
    normal: V3<LANES>,
) -> Sums {
    let mut sums = [[0.0f64; LANES]; 4];
    let mut mask = control.lights;
    while mask != 0 {
        let i = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        if let Some(light) = &lights[i] {
            let (attenuation, diffuse) = light.factors::<FAST>(position, normal, control);
            let factor = attenuation * diffuse;
            // Every component, whether or not the caller reads it: four short vector sums
            // cost less than choosing.
            for (sums, colour) in sums.iter_mut().zip(light.colour) {
                for (sum, factor) in sums.iter_mut().zip(factor.0) {
                    *sum += f64::from(factor * colour);
                }
            }
        }
    }
    sums
}

impl Light {
    /// The attenuation and diffuse factors of this light per lane.
    #[inline(always)]
    fn factors<const FAST: bool>(
        &self,
        position: V3<LANES>,
        normal: V3<LANES>,
        control: &ChannelControl,
    ) -> (Lanes, Lanes) {
        let delta = || {
            [
                F::splat(self.position[0]) - position[0],
                F::splat(self.position[1]) - position[1],
                F::splat(self.position[2]) - position[2],
            ]
        };
        if control.attenuation & 1 == 0 {
            let diffuse = match control.diffuse {
                0 => return (one(), one()),
                1 | 2 => {
                    let ndotl =
                        dot_with::<FAST, LANES>(normal, normalise_with::<FAST, LANES>(delta()));
                    if control.diffuse == 2 {
                        ndotl.max(zero())
                    } else {
                        ndotl
                    }
                }
                _ => return (one(), zero()),
            };
            return (one(), diffuse);
        }
        let specular = control.attenuation == 1;
        let (l, distance) = if specular {
            (self.normalised_position.map(F::splat), zero())
        } else {
            let delta = delta();
            let d = dot_with::<FAST, LANES>(delta, delta).sqrt();
            let usable = lanes::positive_finite(d);
            let l = if FAST {
                let inverse = one() / d;
                [
                    (delta[0] * inverse).or(usable, zero()),
                    (delta[1] * inverse).or(usable, zero()),
                    (delta[2] * inverse).or(usable, zero()),
                ]
            } else {
                [
                    (delta[0] / d).or(usable, zero()),
                    (delta[1] / d).or(usable, zero()),
                    (delta[2] / d).or(usable, zero()),
                ]
            };
            (l, d)
        };
        let ndotl = if specular || matches!(control.diffuse, 1 | 2) {
            dot_with::<FAST, LANES>(normal, l)
        } else {
            zero()
        };
        let diffuse = match control.diffuse {
            0 => one(),
            1 => ndotl,
            2 => ndotl.max(zero()),
            _ => zero(),
        };
        let [k0, k1, k2] = self.k.map(F::splat);
        let direction = self.direction.map(F::splat);
        let (c, denominator) = if specular {
            let c = dot_with::<FAST, LANES>(normal, direction)
                .max(zero())
                .or(ndotl.test(|n| n >= 0.0), zero());
            (c, k0 + k1 * c + k2 * c * c)
        } else {
            let c = dot_with::<FAST, LANES>(l, direction).max(zero());
            let d = distance;
            (c, k0 + k1 * d + k2 * d * d)
        };
        let [a0, a1, a2] = self.a.map(F::splat);
        let numerator = (a0 + a1 * c + a2 * c * c).max(zero());
        let attenuation = zero().or(denominator.test(|d| d == 0.0), numerator / denominator);
        (attenuation, diffuse)
    }
}

/// The draw-constant setup of the fast transform ([`crate::TransformCache::emit_fast`]).
#[derive(Clone, Copy)]
pub(crate) struct FastPlan {
    /// The device position's projection: the draw's projection composed with the viewport and
    /// the device size, in the projection's own form, so that each vertex's device position is
    /// one projection of its view position.
    pub(crate) device: [f32; 6],
    /// The draw's own projection, for the GX clip planes.
    pub(crate) projection: [f32; 6],
    /// The clip planes, as [`FastGroup::code`] bits, that a triangle reaching past needs the
    /// exact transform: the eye and the near plane, where the GPU's clipping would interpolate
    /// colours along the clipped edges in screen space rather than in clip space, and the far
    /// plane when the viewport's depth range does not put the host's far plane where GX has it.
    pub(crate) exact_planes: u32,
    /// How many times the smallest w of a triangle reaching past a side of the viewport its
    /// largest may be before it needs the exact transform. The GPU interpolates colours in
    /// screen space over the whole triangle, where the exact transform does so over the part in
    /// view, whose new corners have their colours from clip space. The two agree for equal w
    /// and differ by under 1% of the range of the colours at [`SIDE_RATIO`].
    pub(crate) side_ratio: f32,
    /// The colours and coordinates each vertex carries, as [`FastOutput`](crate::FastOutput).
    pub(crate) rasters: u8,
    pub(crate) coords: u8,
    /// The channels and coordinates worked out: those carried and those they read.
    pub(crate) channels: u8,
    pub(crate) textures: u8,
}

/// The [`FastGroup::code`] bits of the GX clip planes, in the exact transform's order: the eye
/// (w below 1e-6), left, right, bottom, top, near and far.
pub(crate) const EYE_PLANE: u32 = 1;
pub(crate) const SIDE_PLANES: u32 = 0b1_1110;
pub(crate) const NEAR_PLANE: u32 = 1 << 5;
pub(crate) const FAR_PLANE: u32 = 1 << 6;

/// [`FastPlan::side_ratio`] of a draw whose vertices may have different colours.
pub(crate) const SIDE_RATIO: f32 = 1.04;

/// The positions of [`LANES`] vertices as the fast transform's first pass works them out, for
/// deciding which triangles to keep before anything else about the vertices is.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FastGroup {
    view: V3<LANES>,
    device: [Lanes; 4],
    /// The device position over w, for the winding; only meaningful in front of the eye.
    ndc: [Lanes; 2],
    /// The GX clip planes each vertex is outside of.
    code: [u32; LANES],
}

impl Default for FastGroup {
    fn default() -> Self {
        Self {
            view: [zero(); 3],
            device: [zero(); 4],
            ndc: [zero(); 2],
            code: [0; LANES],
        }
    }
}

impl FastGroup {
    /// The clip planes vertex `vertex` of the draw is outside of, of `groups`.
    #[inline(always)]
    pub(crate) fn code(groups: &[Self], vertex: usize) -> u32 {
        groups[vertex / LANES].code[vertex % LANES]
    }

    /// The clip planes every vertex of `groups` is outside of: the spare lanes of the last
    /// group repeat a vertex.
    pub(crate) fn outside_all(groups: &[Self]) -> u32 {
        groups.iter().fold(u32::MAX, |all, group| {
            group.code.iter().fold(all, |all, &code| all & code)
        })
    }

    /// The w of vertex `vertex` of the draw.
    #[inline(always)]
    pub(crate) fn w(groups: &[Self], vertex: usize) -> f32 {
        groups[vertex / LANES].device[3].0[vertex % LANES]
    }

    /// The device position over w of vertex `vertex` of the draw.
    #[inline(always)]
    pub(crate) fn ndc(groups: &[Self], vertex: usize) -> [f32; 2] {
        // Each value straight from the group, not through a copy of its lanes.
        let [x, y] = &groups[vertex / LANES].ndc;
        let lane = vertex % LANES;
        [x.0[lane], y.0[lane]]
    }
}

/// The fast transform's first pass over a draw's vertices, chosen once per draw for its
/// projection and matrix-index mode: each vertex's view and device positions and the clip
/// planes it is outside of, a group of [`LANES`] per slot. Returns false when the draw needs the
/// exact transform: a vertex's position is not finite.
pub(crate) type FastPositions =
    fn(&mut DrawTransform, &State, &FastPlan, &[Vertex], &mut [FastGroup]) -> bool;

/// The fast transform's second pass, chosen once per draw for its normals and matrix-index
/// mode: the colours and coordinates of the vertices whose bits are set in `alive` (one mask of
/// [`LANES`] bits per group of the first pass), appended to the last argument with their device
/// positions as packed vertices, in draw order.
pub(crate) type FastAttributes =
    fn(&mut DrawTransform, &State, &FastPlan, &[Vertex], &[FastGroup], &[u8], &mut Vec<u8>);

impl DrawTransform {
    /// The fast position pass for the draw just updated.
    pub(crate) fn fast_positions_routine(&self) -> FastPositions {
        match (self.orthographic, self.fast_varying()) {
            (false, false) => Self::fast_positions::<false, false>,
            (true, false) => Self::fast_positions::<true, false>,
            (false, true) => Self::fast_positions::<false, true>,
            (true, true) => Self::fast_positions::<true, true>,
        }
    }

    /// The fast attribute pass for the draw just updated; `normal` when a channel it works out
    /// lights normals.
    pub(crate) fn fast_attributes_routine(&self, normal: bool) -> FastAttributes {
        match (normal, self.fast_varying()) {
            (false, false) => Self::fast_attributes::<false, false>,
            (true, false) => Self::fast_attributes::<true, false>,
            (false, true) => Self::fast_attributes::<false, true>,
            (true, true) => Self::fast_attributes::<true, true>,
        }
    }

    fn fast_varying(&self) -> bool {
        self.position_matrix.varying || self.varying_textures()
    }

    fn fast_positions<const ORTHOGRAPHIC: bool, const VARYING: bool>(
        &mut self,
        state: &State,
        plan: &FastPlan,
        vertices: &[Vertex],
        out: &mut [FastGroup],
    ) -> bool {
        let (groups, tail) = vertices.as_chunks::<LANES>();
        let mut bad = Mask::none();
        for (group, slot) in groups.iter().zip(&mut *out) {
            let rejected = self.fast_position_lanes::<ORTHOGRAPHIC, VARYING>(
                state,
                plan,
                group.each_ref(),
                slot,
            );
            bad = lanes::or(bad, rejected);
        }
        // The spare lanes of the last group repeat its last vertex.
        if let Some(last) = tail.last() {
            let group = std::array::from_fn(|lane| tail.get(lane).unwrap_or(last));
            let rejected = self.fast_position_lanes::<ORTHOGRAPHIC, VARYING>(
                state,
                plan,
                group,
                &mut out[groups.len()],
            );
            bad = lanes::or(bad, rejected);
        }
        !bad.any()
    }

    /// The positions of [`LANES`] vertices into `out`; returns the lanes whose draw needs the
    /// exact transform.
    #[inline(always)]
    fn fast_position_lanes<const ORTHOGRAPHIC: bool, const VARYING: bool>(
        &mut self,
        state: &State,
        plan: &FastPlan,
        vertices: [&Vertex; LANES],
        out: &mut FastGroup,
    ) -> Mask<LANES> {
        let input = attribute(&vertices, |vertex| vertex.position);
        let matrix: Matrix4<LANES> =
            rows::<VARYING, 4>(&mut self.position_matrix, state, 0, |lane| {
                vertices[lane].position_matrix & 63
            });
        let [x, y, z] = input;
        let view = matrix4_with::<true, LANES>(&matrix, [x, y, z, one()], true);

        // The device position, straight from the view position: the GPU divides by w and
        // clips what is left of each triangle kept.
        let [x, y, z] = view;
        let [a, b, c, d, e, f] = plan.device.map(F::splat);
        let device = if ORTHOGRAPHIC {
            [
                lanes::fused(a, x, b),
                lanes::fused(c, y, d),
                lanes::fused(e, z, f),
                one(),
            ]
        } else {
            [
                lanes::fused(a, x, b * z),
                lanes::fused(c, y, d * z),
                lanes::fused(e, z, f),
                z.map(|z| -z),
            ]
        };
        let finite = |value: Lanes| value.test(f32::is_finite);
        let valid = and(
            and(finite(device[0]), finite(device[1])),
            and(finite(device[2]), finite(device[3])),
        );

        // The GX clip planes each vertex is outside of, as the exact transform has them.
        let [a, b, c, d, e, f] = plan.projection.map(F::splat);
        let [clip_x, clip_y] = if ORTHOGRAPHIC {
            [lanes::fused(a, x, b), lanes::fused(c, y, d)]
        } else {
            [lanes::fused(a, x, b * z), lanes::fused(c, y, d * z)]
        };
        let clip_z = lanes::fused(e, z, f);
        let w = device[3];
        let below = |value: Lanes| value.test(|v| v < 0.0);
        let outside_of = [
            if ORTHOGRAPHIC {
                Mask::none()
            } else {
                below(w - F::splat(1e-6))
            },
            below(clip_x + w),
            below(w - clip_x),
            below(clip_y + w),
            below(w - clip_y),
            below(clip_z + w),
            clip_z.test(|v| v > 0.0),
        ];
        // The composed depth can round a vertex on one of GX's depth planes to just past the
        // device's, where the GPU would clip away a whole triangle lying on the plane. A vertex
        // GX keeps stays within the device's depth range.
        let [_, _, _, _, _, before_near, past_far] = outside_of;
        let mut device = device;
        device[2] = device[2].or(
            lanes::or(before_near, past_far),
            device[2].max(F::splat(0.0)).min(w),
        );
        let ndc = if ORTHOGRAPHIC {
            [device[0], device[1]]
        } else {
            let inverse = one() / w;
            [device[0] * inverse, device[1] * inverse]
        };
        let mut code = [0; LANES];
        for (plane, outside) in outside_of.iter().enumerate() {
            for (code, bit) in code.iter_mut().zip(outside.bit(1 << plane)) {
                *code |= bit;
            }
        }
        *out = FastGroup {
            view,
            device,
            ndc,
            code,
        };
        lanes::not(valid)
    }

    fn fast_attributes<const NORMAL: bool, const VARYING: bool>(
        &mut self,
        state: &State,
        plan: &FastPlan,
        vertices: &[Vertex],
        points: &[FastGroup],
        alive: &[u8],
        out: &mut Vec<u8>,
    ) {
        // Whole groups, as the first pass had them: a group with any vertex alive is worked out
        // whole, which costs less than gathering the vertices alive into groups of their own.
        let (groups, tail) = vertices.as_chunks::<LANES>();
        for ((group, point), &mask) in groups.iter().zip(points).zip(alive) {
            if mask != 0 {
                self.fast_attribute_lanes::<NORMAL, VARYING>(
                    state,
                    plan,
                    group.each_ref(),
                    point,
                    mask,
                    out,
                );
            }
        }
        // The spare lanes of the last group repeat its last vertex and are never alive.
        if let Some(last) = tail.last()
            && alive[groups.len()] != 0
        {
            let group = std::array::from_fn(|lane| tail.get(lane).unwrap_or(last));
            self.fast_attribute_lanes::<NORMAL, VARYING>(
                state,
                plan,
                group,
                &points[groups.len()],
                alive[groups.len()],
                out,
            );
        }
    }

    /// The colours and coordinates of [`LANES`] vertices whose positions are `point`; appends
    /// those whose bits are set in `alive` to `out` with their device positions.
    #[inline(always)]
    fn fast_attribute_lanes<const NORMAL: bool, const VARYING: bool>(
        &mut self,
        state: &State,
        plan: &FastPlan,
        vertices: [&Vertex; LANES],
        point: &FastGroup,
        alive: u8,
        out: &mut Vec<u8>,
    ) {
        let FastGroup {
            view: position,
            device,
            ..
        } = *point;
        let normal = if NORMAL {
            let matrix: Matrix3<LANES> =
                rows::<VARYING, 3>(&mut self.normal_matrix, state, 0x400, |lane| {
                    (vertices[lane].position_matrix & 63) % 32
                });
            normalise_with::<true, LANES>(matrix3_with::<true, LANES>(
                &matrix,
                attribute(&vertices, |vertex| vertex.normals[0]),
            ))
        } else {
            [zero(); 3]
        };

        let mut colours = [[zero(); 4]; 2];
        for (i, (colour, channel)) in colours.iter_mut().zip(&self.channels).enumerate() {
            if plan.channels & (1 << i) == 0 {
                continue;
            }
            let vertex = || {
                let values = vertices.map(|vertex| vertex.colours[i]);
                let component =
                    |c: usize| F(std::array::from_fn(|lane| f32::from(values[lane][c])));
                [component(0), component(1), component(2), component(3)]
            };
            *colour = match channel {
                Channel::Constant(colour) => colour.map(F::splat),
                Channel::Vertex => vertex(),
                Channel::VertexRgb(a) => {
                    let [r, g, b, _] = vertex();
                    [r, g, b, F::splat(*a)]
                }
                Channel::VertexAlpha([r, g, b]) => {
                    [F::splat(*r), F::splat(*g), F::splat(*b), vertex()[3]]
                }
                Channel::Lit(channel) => {
                    channel.colour::<true>(&vertices, i, position, normal, &self.lights)
                }
            };
        }

        let mut coords = [[zero(); 3]; 8];
        if plan.textures != 0 {
            let tex_count = self.viewport.tex_count;
            let needed = plan.textures;
            if self.texture_inputs.is_some() {
                self.regular_textures::<VARYING, true>(
                    state,
                    &vertices,
                    tex_count,
                    needed,
                    &mut coords,
                );
            } else if self.has_emboss {
                self.embossed_textures::<VARYING, true>(
                    state,
                    &vertices,
                    position,
                    &colours,
                    tex_count,
                    needed,
                    &mut coords,
                );
            } else {
                self.generated_textures::<VARYING, false, true>(
                    state,
                    &vertices,
                    position,
                    &colours,
                    tex_count,
                    needed,
                    &mut coords,
                );
            }
        }

        let packed = Packed {
            device,
            colours: &colours,
            coords: &coords,
            rasters: plan.rasters,
            textures: plan.coords,
        };
        // Each lane is written with its index known when compiling, so that its values come
        // straight out of their vector registers.
        if alive & 1 != 0 {
            packed.write::<0>(out);
        }
        if alive & 2 != 0 {
            packed.write::<{ 1 % LANES }>(out);
        }
        if alive & 4 != 0 {
            packed.write::<{ 2 % LANES }>(out);
        }
        if alive & 8 != 0 {
            packed.write::<{ 3 % LANES }>(out);
        }
    }
}

/// A group of lanes' fast-transform results, appended as packed vertices.
struct Packed<'a> {
    device: [Lanes; 4],
    colours: &'a [[Lanes; 4]; 2],
    coords: &'a [V3<LANES>; 8],
    rasters: u8,
    textures: u8,
}

impl Packed<'_> {
    /// Appends lane `LANE`'s device position, then each colour in `rasters` and each coordinate
    /// in `textures` in order: the CPU-path vertex layout of those inputs.
    #[inline(always)]
    fn write<const LANE: usize>(&self, out: &mut Vec<u8>) {
        let words = |values: &[Lanes]| -> [f32; 4] {
            std::array::from_fn(|i| values.get(i).map_or(0.0, |value| value.0[LANE]))
        };
        push_words(out, &words(&self.device));
        let mut mask = self.rasters;
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            push_words(out, &words(&self.colours[index]));
        }
        let mut mask = self.textures;
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let [s, t, q] = self.coords[index].map(|value| value.0[LANE]);
            push_words(out, &[s, t, q]);
        }
    }
}

#[inline(always)]
fn push_words<const N: usize>(bytes: &mut Vec<u8>, words: &[f32; N]) {
    bytes.extend_from_slice(words.map(f32::to_le_bytes).as_flattened());
}
