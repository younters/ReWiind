use alchemii_gx::{Primitive, State};
use alchemii_render::{Draw, HEIGHT, Rect, WIDTH};
use alchemii_shader::VertexInputs;
use alchemii_transform::{
    FastOutput, FastPass, HorizontalMapping, PointRef, ShapeRef, TransformCache, device_position,
    viewport_bounds,
};

use crate::images::Sampling;

#[cfg(test)]
const WORDS_PER_VERTEX: usize = 36;
/// The stride of a vertex with every colour and coordinate.
#[cfg(test)]
pub const STRIDE: u64 = (WORDS_PER_VERTEX * size_of::<f32>()) as u64;
const NO_OFFSET: u8 = u8::MAX;

/// Where a CPU-path vertex keeps its values: the clip position, then the colours and texture
/// coordinates of [`VertexInputs`] in order, packed. A layout of every input is the original
/// 144-byte vertex.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    stride: u8,
    inputs: VertexInputs,
    colours: [u8; 2],
    coords: [u8; 8],
}

impl Layout {
    pub const FULL: Self = Self::new(VertexInputs::ALL);

    pub const fn new(inputs: VertexInputs) -> Self {
        let mut offset = 16;
        let mut colours = [NO_OFFSET; 2];
        let mut index = 0;
        while index < 2 {
            if inputs.rasters & (1 << index) != 0 {
                colours[index] = offset;
                offset += 16;
            }
            index += 1;
        }
        let mut coords = [NO_OFFSET; 8];
        let mut index = 0;
        while index < 8 {
            if inputs.coords & (1 << index) != 0 {
                coords[index] = offset;
                offset += 12;
            }
            index += 1;
        }
        Self {
            stride: offset,
            inputs: VertexInputs {
                rasters: inputs.rasters & 3,
                coords: inputs.coords,
            },
            colours,
            coords,
        }
    }

    pub fn stride(self) -> usize {
        usize::from(self.stride)
    }

    fn coord(self, index: usize) -> Option<usize> {
        let offset = self.coords[index];
        (offset != NO_OFFSET).then_some(usize::from(offset))
    }

    /// The vertex attributes at the shader's locations: position 0, colours 1-2, coordinates 3-10.
    pub fn attributes(self) -> Vec<alchemii_gfx::VertexAttribute> {
        let attribute = |location, format, offset| alchemii_gfx::VertexAttribute {
            format,
            offset: u32::from(offset),
            location,
        };
        let colours = (0..2).filter(|&i| self.colours[i] != NO_OFFSET).map(|i| {
            attribute(
                1 + i as u32,
                alchemii_gfx::VertexFormat::Float32x4,
                self.colours[i],
            )
        });
        let coords = (0..8).filter(|&i| self.coords[i] != NO_OFFSET).map(|i| {
            attribute(
                3 + i as u32,
                alchemii_gfx::VertexFormat::Float32x3,
                self.coords[i],
            )
        });
        std::iter::once(attribute(0, alchemii_gfx::VertexFormat::Float32x4, 0))
            .chain(colours)
            .chain(coords)
            .collect()
    }
}

/// The part of `scissor` that triangles with these clip positions (x, y and w) can touch on a
/// target of `size` pixels.
pub fn touched(
    scissor: alchemii_gfx::Rect,
    size: [u32; 2],
    positions: impl Iterator<Item = [f32; 3]>,
) -> alchemii_gfx::Rect {
    let size = size.map(|v| v as f32);
    let (mut low, mut high) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
    for [x, y, w] in positions {
        // Behind the eye, or no number: the triangle may reach anywhere.
        if !(w > 0.0 && x.is_finite() && y.is_finite()) {
            return scissor;
        }
        let at = [(x / w + 1.0) * 0.5 * size[0], (1.0 - y / w) * 0.5 * size[1]];
        for i in 0..2 {
            low[i] = low[i].min(at[i]);
            high[i] = high[i].max(at[i]);
        }
    }
    // A pixel more on each side covers rounding here and in the GPU.
    let start = low.map(|v| (v.floor() - 1.0).max(0.0) as u32);
    let end = high.map(|v| (v.ceil() + 1.0).max(0.0) as u32);
    let area = scissor.intersection(alchemii_gfx::Rect {
        x: start[0],
        y: start[1],
        width: end[0].saturating_sub(start[0]),
        height: end[1].saturating_sub(start[1]),
    });
    if area.is_empty() {
        // Nothing of it shows, but a pass area without pixels would mean the whole picture.
        return alchemii_gfx::Rect {
            width: scissor.width.min(1),
            height: scissor.height.min(1),
            ..scissor
        };
    }
    area
}

pub fn scissor(state: &State) -> Rect {
    let offset = state.bp(0x59);
    let low = state.bp(0x20);
    let high = state.bp(0x21);
    let axes = [
        ((offset & 1023) * 2, 12, WIDTH),
        ((offset >> 10 & 1023) * 2, 0, HEIGHT),
    ];
    let [(x, width), (y, height)] = axes.map(|(offset, shift, limit)| {
        let at = |word: u32| (word >> shift & 4095).saturating_sub(offset).min(limit);
        let end = ((high >> shift & 4095) + 1)
            .saturating_sub(offset)
            .min(limit);
        let start = at(low);
        (start, end.saturating_sub(start))
    });
    Rect {
        x,
        y,
        width,
        height,
    }
}

/// The guest pixels the draw may cover: its scissor around its transformed vertices. `None` when
/// it covers nothing.
pub fn covered(draw: &Draw) -> Option<Rect> {
    let layout = Layout::FULL;
    let mut vertices = Vec::new();
    append_cached(
        draw,
        &mut TransformCache::default(),
        &mut vertices,
        &mut Vec::new(),
        layout,
        false,
    );
    let scissor = scissor(&draw.state);
    let mut low = [f32::INFINITY; 2];
    let mut high = [f32::NEG_INFINITY; 2];
    for vertex in vertices.chunks_exact(layout.stride()) {
        let [x, y, _, w] = std::array::from_fn(|i| {
            f32::from_le_bytes(vertex[4 * i..][..4].try_into().expect("a position"))
        });
        if w <= 0.0 {
            return Some(scissor);
        }
        let at = [
            (x / w + 1.0) / 2.0 * WIDTH as f32,
            (1.0 - y / w) / 2.0 * HEIGHT as f32,
        ];
        for axis in 0..2 {
            low[axis] = low[axis].min(at[axis]);
            high[axis] = high[axis].max(at[axis]);
        }
    }
    let axis = |start: u32, length: u32, low: f32, high: f32| {
        let end = (start + length).min(high.max(0.0).ceil() as u32);
        let start = start.max(low.max(0.0) as u32);
        (start, end.saturating_sub(start))
    };
    let (x, width) = axis(scissor.x, scissor.width, low[0], high[0]);
    let (y, height) = axis(scissor.y, scissor.height, low[1], high[1]);
    (width != 0 && height != 0).then_some(Rect {
        x,
        y,
        width,
        height,
    })
}

/// Whether the draw's triangles share their vertices through indices: those of strips, fans and
/// quads do. On Metal, sharing indices can change texture derivatives at a common edge, so
/// unless `share_gradient_vertices` says the backend's derivatives do not depend on it, a draw
/// keeps independent vertices when those derivatives affect its texture sampling.
pub fn use_indices(draw: &Draw, share_gradient_vertices: bool) -> bool {
    draw.primitive != Primitive::Triangles
        && (share_gradient_vertices || !gradients_affect_sampling(draw))
}

fn gradients_affect_sampling(draw: &Draw) -> bool {
    draw.images.iter().enumerate().any(|(map, image)| {
        image.as_ref().is_some_and(|image| {
            let unit = (map / 4 * 32 + map % 4) as u8;
            Sampling::new(draw.state.bp(0x80 + unit), draw.state.bp(0x84 + unit))
                .depends_on_gradients(image.levels.len())
        })
    })
}

/// Whether the fast transform takes draws of `primitive`: triangles of any kind.
pub fn fast_primitive(primitive: Primitive) -> bool {
    matches!(
        primitive,
        Primitive::Triangles | Primitive::TriangleStrip | Primitive::TriangleFan | Primitive::Quads
    )
}

/// `[x, y, width, height]`, a scissor rectangle in device pixels of `scale` per EFB pixel,
/// limited to the pixels whose centres are inside the GX viewport of `state`: what the GX x and
/// y clip planes keep of a triangle in front of the eye, which the fast transform leaves the
/// GPU to clip only at the edges of the EFB.
pub fn within_viewport([x, y, width, height]: [u32; 4], state: &State, scale: u32) -> [u32; 4] {
    let Some(bounds) = viewport_bounds(state) else {
        return [x, y, width, height];
    };
    // The first pixel whose centre is at or past an edge.
    let edge = |value: f32| {
        (value * scale as f32 - 0.5)
            .ceil()
            .clamp(0.0, u32::MAX as f32) as u32
    };
    let [left, top, right, bottom] = bounds.map(edge);
    let [start_x, start_y] = [x.max(left), y.max(top)];
    let [end_x, end_y] = [(x + width).min(right), (y + height).min(bottom)];
    [
        start_x,
        start_y,
        end_x.saturating_sub(start_x),
        end_y.saturating_sub(start_y),
    ]
}

/// Appends the draw's triangles through the fast transform
/// ([`TransformCache::emit_fast`]), or through the exact one ([`append_cached`]) when the draw
/// needs it. `vertices` must already end at a whole vertex of `layout` ([`align`]).
pub fn append_fast(
    draw: &Draw,
    transform: &mut TransformCache,
    vertices: &mut Vec<u8>,
    indices: &mut Vec<u8>,
    layout: Layout,
    indexed: bool,
) {
    let pass = begin_fast(draw, transform);
    finish_fast(draw, pass, transform, vertices, indices, layout, indexed);
}

/// The fast transform's position pass of the draw ([`TransformCache::begin_fast`]), which
/// finds whether it packs anything before its vertex layout is chosen.
pub fn begin_fast(draw: &Draw, transform: &mut TransformCache) -> FastPass {
    begin_fast_run(draw, &[], transform)
}

/// [`begin_fast`] of the draws `counts` divides the vertices of `draw` into, unless it is empty
/// ([`TransformCache::begin_fast_run`]).
pub fn begin_fast_run(draw: &Draw, counts: &[u16], transform: &mut TransformCache) -> FastPass {
    transform.begin_fast_run(
        &draw.state,
        draw.primitive,
        &draw.vertices,
        counts,
        [WIDTH as f32, HEIGHT as f32],
    )
}

/// [`append_fast`] of a draw whose position pass [`begin_fast`] has just done.
pub fn finish_fast(
    draw: &Draw,
    pass: FastPass,
    transform: &mut TransformCache,
    vertices: &mut Vec<u8>,
    indices: &mut Vec<u8>,
    layout: Layout,
    indexed: bool,
) {
    match pass {
        FastPass::Exact => append_cached(draw, transform, vertices, indices, layout, indexed),
        FastPass::Done(_) => {}
        FastPass::Pending(_) => {
            let output = FastOutput {
                rasters: layout.inputs.rasters,
                coords: layout.inputs.coords,
                device: [WIDTH as f32, HEIGHT as f32],
                indexed,
            };
            debug_assert_eq!(output.stride(), layout.stride());
            let stride = layout.stride();
            // Triangle lists are drawn without indices, so their exact triangles are too.
            let index_exact = indexed && draw.primitive != Primitive::Triangles;
            transform.finish_fast(
                &draw.state,
                draw.primitive,
                &draw.vertices,
                output,
                vertices,
                indices,
                |vertices, indices, shape| {
                    if let ShapeRef::Triangle(points) = shape {
                        for point in points {
                            if index_exact {
                                let index = vertex_count(vertices, stride);
                                indices.extend_from_slice(&index.to_le_bytes());
                            }
                            pack_next(vertices, point, layout);
                        }
                    }
                },
            );
        }
    }
}

#[cfg(test)]
pub fn append(draw: &Draw, vertices: &mut Vec<u8>, indices: &mut Vec<u8>) {
    let mut cache = TransformCache::default();
    append_cached(
        draw,
        &mut cache,
        vertices,
        indices,
        Layout::FULL,
        use_indices(draw, false),
    );
}

pub fn append_cached(
    draw: &Draw,
    transform: &mut TransformCache,
    vertices: &mut Vec<u8>,
    indices: &mut Vec<u8>,
    layout: Layout,
    indexed: bool,
) {
    append_mapped_cached(draw, transform, vertices, indices, None, layout, indexed);
}

/// Appends the draw's triangles as vertices of `layout`, through indices when `indexed`
/// ([`use_indices`]). `mapping` is a wide-screen mapping and the render width it maps to.
/// `vertices` must already end at a whole vertex of that layout ([`align`]); indices count
/// vertices from its start.
pub fn append_mapped_cached(
    draw: &Draw,
    transform: &mut TransformCache,
    vertices: &mut Vec<u8>,
    indices: &mut Vec<u8>,
    mapping: Option<(HorizontalMapping, f32)>,
    layout: Layout,
    indexed: bool,
) {
    let horizontal = mapping.map(|(horizontal, _)| horizontal);
    let render_width = mapping.map_or(WIDTH as f32, |(_, width)| width);
    let stride = layout.stride();
    let size = draw.state.bp(0x22);
    let line = (size & 255) as f32 / 12.0;
    let point = (size >> 8 & 255) as f32 / 12.0;
    let offset = match draw.primitive {
        Primitive::Lines | Primitive::LineStrip if line != 0.0 => {
            TextureOffset::new(&draw.state, size, 16, 18)
        }
        Primitive::Points if point != 0.0 => TextureOffset::new(&draw.state, size, 19, 19),
        Primitive::Lines | Primitive::LineStrip | Primitive::Points => return,
        _ => TextureOffset::default(),
    };
    let input_len = draw.vertices.len();
    let est_tris = match draw.primitive {
        Primitive::Triangles => input_len / 3,
        Primitive::Quads => (input_len / 4) * 2,
        Primitive::TriangleStrip | Primitive::TriangleFan => input_len.saturating_sub(2),
        _ => 0,
    };
    if est_tris != 0 {
        if indexed {
            vertices.reserve(input_len * stride);
            indices.reserve(est_tris * 3 * size_of::<u32>());
        } else {
            vertices.reserve(est_tris * 3 * stride);
        }
    }
    let mut recent_keys = [usize::MAX; 4];
    let mut recent_verts = [0u32; 4];
    let mut next_index = vertex_count(vertices, stride);
    // Triangles' points carry their device positions, worked out with the transform's vertex
    // lanes; lines and points move theirs first and work them out again.
    transform.emit_shapes_device(
        &draw.state,
        draw.primitive,
        &draw.vertices,
        horizontal,
        [render_width, HEIGHT as f32],
        |shape| match shape {
            ShapeRef::Triangle(points) => {
                if !indexed {
                    for point in points {
                        pack_next(vertices, point, layout);
                    }
                    return;
                }
                let mut tri = [0u32; 3];
                for (slot_out, point) in tri.iter_mut().zip(points) {
                    let source = point.source_index();
                    if let Some(source) = source {
                        let bucket = source & 3;
                        if recent_keys[bucket] == source {
                            *slot_out = recent_verts[bucket];
                            continue;
                        }
                        let vertex = next_index;
                        next_index = next_index.wrapping_add(1);
                        pack_next(vertices, point, layout);
                        recent_keys[bucket] = source;
                        recent_verts[bucket] = vertex;
                        *slot_out = vertex;
                    } else {
                        let vertex = next_index;
                        next_index = next_index.wrapping_add(1);
                        pack_next(vertices, point, layout);
                        *slot_out = vertex;
                    }
                }
                indices.extend_from_slice(tri.map(u32::to_le_bytes).as_flattened());
            }
            ShapeRef::Line([a, b]) => {
                let [ax, ay, _, _] = a.position;
                let [bx, by, _, _] = b.position;
                let [x, y] = if (ax - bx).abs() > (ay - by).abs() {
                    [0.0, line]
                } else {
                    [line, 0.0]
                };
                quad(
                    vertices,
                    indexed.then_some(&mut *indices),
                    (offset, render_width, layout),
                    [a, b, b, a],
                    [[-x, -y], [-x, -y], [x, y], [x, y]],
                    [[0.0; 2], [0.0; 2], [1.0; 2], [1.0; 2]],
                );
            }
            ShapeRef::Point(p) => {
                let h = point;
                quad(
                    vertices,
                    indexed.then_some(&mut *indices),
                    (offset, render_width, layout),
                    [p; 4],
                    [[-h, -h], [h, -h], [h, h], [-h, h]],
                    [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
                );
            }
        },
    );
}

#[derive(Clone, Copy, Default)]
struct TextureOffset {
    mask: u8,
    delta: f32,
}

impl TextureOffset {
    fn new(state: &State, size: u32, shift: u32, flag: u32) -> Self {
        let delta = [0.0, 0.0625, 0.125, 0.25, 0.5, 1.0, 0.0, 0.0][(size >> shift & 7) as usize];
        let mask = (0..8).fold(0, |mask, coord| {
            let enabled = state.bp(0x30 + coord * 2) & (1 << flag) != 0;
            mask | (u8::from(enabled) << coord)
        });
        Self { mask, delta }
    }
}

pub fn vertex_count(bytes: &[u8], stride: usize) -> u32 {
    (bytes.len() / stride) as u32
}

/// Pads `bytes` with zeros to a whole number of `stride`-byte vertices and returns that
/// number: the index of the next vertex appended with this stride. Draws of different layouts
/// share one vertex buffer this way, each indexing it with its own stride.
pub fn align(bytes: &mut Vec<u8>, stride: usize) -> u32 {
    let count = bytes.len().div_ceil(stride);
    bytes.resize(count * stride, 0);
    count as u32
}

/// Appends `p` as a vertex of `layout`.
#[inline]
fn pack_next(bytes: &mut Vec<u8>, p: PointRef<'_>, layout: Layout) {
    let d = p.device;
    match (layout.inputs.rasters, layout.inputs.coords) {
        (0b01, 0b0000_0001) => {
            let c0 = p.colours().first().copied().unwrap_or([0.0; 4]);
            let t0 = p.textures().first().copied().unwrap_or([0.0; 3]);
            let words = [
                d[0], d[1], d[2], d[3], c0[0], c0[1], c0[2], c0[3], t0[0], t0[1], t0[2],
            ];
            push_words(bytes, &words);
        }
        (0b01, 0b0000_0000) => {
            let c0 = p.colours().first().copied().unwrap_or([0.0; 4]);
            let words = [d[0], d[1], d[2], d[3], c0[0], c0[1], c0[2], c0[3]];
            push_words(bytes, &words);
        }
        (0b00, 0b0000_0001) => {
            let t0 = p.textures().first().copied().unwrap_or([0.0; 3]);
            let words = [d[0], d[1], d[2], d[3], t0[0], t0[1], t0[2]];
            push_words(bytes, &words);
        }
        (0b01, 0b0000_0011) => {
            let c0 = p.colours().first().copied().unwrap_or([0.0; 4]);
            let coords = p.textures();
            let t0 = coords.first().copied().unwrap_or([0.0; 3]);
            let t1 = coords.get(1).copied().unwrap_or([0.0; 3]);
            let words = [
                d[0], d[1], d[2], d[3], c0[0], c0[1], c0[2], c0[3], t0[0], t0[1], t0[2], t1[0],
                t1[1], t1[2],
            ];
            push_words(bytes, &words);
        }
        (0b01, 0b0000_0111) => {
            let c0 = p.colours().first().copied().unwrap_or([0.0; 4]);
            let coords = p.textures();
            let t0 = coords.first().copied().unwrap_or([0.0; 3]);
            let t1 = coords.get(1).copied().unwrap_or([0.0; 3]);
            let t2 = coords.get(2).copied().unwrap_or([0.0; 3]);
            let words = [
                d[0], d[1], d[2], d[3], c0[0], c0[1], c0[2], c0[3], t0[0], t0[1], t0[2], t1[0],
                t1[1], t1[2], t2[0], t2[1], t2[2],
            ];
            push_words(bytes, &words);
        }
        (0b11, 0b0000_0001) => {
            let colours = p.colours();
            let c0 = colours.first().copied().unwrap_or([0.0; 4]);
            let c1 = colours.get(1).copied().unwrap_or([0.0; 4]);
            let t0 = p.textures().first().copied().unwrap_or([0.0; 3]);
            let words = [
                d[0], d[1], d[2], d[3], c0[0], c0[1], c0[2], c0[3], c1[0], c1[1], c1[2], c1[3],
                t0[0], t0[1], t0[2],
            ];
            push_words(bytes, &words);
        }
        (0b11, 0b0000_0011) => {
            let colours = p.colours();
            let c0 = colours.first().copied().unwrap_or([0.0; 4]);
            let c1 = colours.get(1).copied().unwrap_or([0.0; 4]);
            let coords = p.textures();
            let t0 = coords.first().copied().unwrap_or([0.0; 3]);
            let t1 = coords.get(1).copied().unwrap_or([0.0; 3]);
            let words = [
                d[0], d[1], d[2], d[3], c0[0], c0[1], c0[2], c0[3], c1[0], c1[1], c1[2], c1[3],
                t0[0], t0[1], t0[2], t1[0], t1[1], t1[2],
            ];
            push_words(bytes, &words);
        }
        (0b11, 0b0000_0000) => {
            let colours = p.colours();
            let c0 = colours.first().copied().unwrap_or([0.0; 4]);
            let c1 = colours.get(1).copied().unwrap_or([0.0; 4]);
            let words = [
                d[0], d[1], d[2], d[3], c0[0], c0[1], c0[2], c0[3], c1[0], c1[1], c1[2], c1[3],
            ];
            push_words(bytes, &words);
        }
        (0b00, 0b0000_0011) => {
            let coords = p.textures();
            let t0 = coords.first().copied().unwrap_or([0.0; 3]);
            let t1 = coords.get(1).copied().unwrap_or([0.0; 3]);
            let words = [
                d[0], d[1], d[2], d[3], t0[0], t0[1], t0[2], t1[0], t1[1], t1[2],
            ];
            push_words(bytes, &words);
        }
        (0b00, 0b0000_0000) => push_words(bytes, &d),
        _ => push_vertex(bytes, p, layout),
    }
}

fn quad(
    bytes: &mut Vec<u8>,
    indices: Option<&mut Vec<u8>>,
    (offset, render_width, layout): (TextureOffset, f32, Layout),
    points: [PointRef<'_>; 4],
    shifts: [[f32; 2]; 4],
    corners: [[f32; 2]; 4],
) {
    let start = bytes.len();
    let stride = layout.stride();
    bytes.reserve(if indices.is_some() { 4 } else { 6 } * stride);
    for (i, mut p) in points.into_iter().enumerate() {
        p.position[0] += shifts[i][0];
        p.position[1] += shifts[i][1];
        p.device = device_position(p.position, render_width, HEIGHT as f32);
        pack_next(bytes, p, layout);
        let vertex = bytes.len() - stride;
        let out = &mut bytes[vertex..];
        let mut mask = offset.mask;
        while mask != 0 {
            let coord = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            // A coordinate the layout leaves out is one no shader of the draw reads.
            let Some(start) = layout.coord(coord) else {
                continue;
            };
            let [s, t, q] = p.textures().get(coord).copied().unwrap_or([0.0; 3]);
            let q = if q == 0.0 { 1.0 } else { q };
            write_words(
                &mut out[start..start + 8],
                &[
                    s + q * offset.delta * corners[i][0],
                    t + q * offset.delta * corners[i][1],
                ],
            );
        }
    }
    if let Some(indices) = indices {
        let base = (start / stride) as u32;
        for corner in [0, 1, 2, 0, 2, 3] {
            indices.extend_from_slice(&(base + corner).to_le_bytes());
        }
    } else {
        // The first three corners are already in order. Duplicate the last two
        // corners for the second triangle, then replace its first corner.
        bytes.extend_from_within(start + 2 * stride..);
        bytes.copy_within(start..start + stride, start + 3 * stride);
    }
}

/// Appends the device position of `p`, then each colour and texture coordinate `layout`
/// keeps, in order. The layout packs them with no gaps, so this writes each byte of the vertex
/// once. A colour or coordinate past the point's own is zero, so omitted interpolants keep
/// their original GPU values. Every value kept has the same bytes in every layout.
#[inline(never)]
fn push_vertex(bytes: &mut Vec<u8>, p: PointRef<'_>, layout: Layout) {
    let mut buf = [[0u8; 4]; 36];
    let mut n = 0usize;
    for w in p.device {
        buf[n] = w.to_le_bytes();
        n += 1;
    }
    let colours = p.colours();
    let mut mask = layout.inputs.rasters;
    while mask != 0 {
        let index = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        for &w in colours.get(index).unwrap_or(&[0.0; 4]) {
            buf[n] = w.to_le_bytes();
            n += 1;
        }
    }
    let coords = p.textures();
    let mut mask = layout.inputs.coords;
    while mask != 0 {
        let index = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        for &w in coords.get(index).unwrap_or(&[0.0; 3]) {
            buf[n] = w.to_le_bytes();
            n += 1;
        }
    }
    bytes.extend_from_slice(buf[..n].as_flattened());
}

#[inline(always)]
fn push_words<const N: usize>(bytes: &mut Vec<u8>, words: &[f32; N]) {
    bytes.extend_from_slice(words.map(f32::to_le_bytes).as_flattened());
}

fn write_words(out: &mut [u8], words: &[f32]) {
    for (slot, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(words) {
        *slot = word.to_le_bytes();
    }
}

#[cfg(test)]
mod tests;
