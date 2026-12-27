use super::indirect::{Indirect, Lookup, signed24};
use super::sampler::Sampler;
use super::{Format, HEIGHT, Memory, Pixel, Renderer, WIDTH, Z24};
use alchemii_gx::{Primitive, State, Vertex};
use alchemii_pixel::{Combiner, Fog, Registers, alpha_test, output};
use alchemii_transform::{Point, Shape, transform};

const SUBPIXELS: i64 = 16;

pub(super) struct Draw {
    bounds: Bounds,
    coords: [Coordinate; 8],
    coord_mask: u8,
    lod_mask: u8,
    lookups: [Option<Lookup>; 4],
    indirect: [Indirect; 16],
    maps: [Option<Sampler>; 8],
    combiner: Combiner,
    z_mode: u32,
    early_z: bool,
    z_texture: u32,
    z_offset: u32,
    alpha: u32,
    fog: Fog,
    colour: u32,
    destination_alpha: u32,
    format: Format,
    line_width: f32,
    point_width: f32,
}

#[derive(Clone, Copy, Default)]
struct Coordinate {
    scale: [f64; 2],
    line_offset: f64,
    point_offset: f64,
}

#[derive(Clone, Copy)]
struct Bounds {
    x: [i64; 2],
    y: [i64; 2],
}

impl Bounds {
    fn scissor(state: &State) -> Self {
        let offset = state.bp(0x59);
        let origin_x = i64::from(offset & 1023) * 2;
        let origin_y = i64::from(offset >> 10 & 1023) * 2;
        let low = state.bp(0x20);
        let high = state.bp(0x21);
        Self {
            x: [
                (i64::from(low >> 12) - origin_x).max(0),
                (i64::from(high >> 12) - origin_x).min(WIDTH as i64 - 1),
            ],
            y: [
                (i64::from(low & 4095) - origin_y).max(0),
                (i64::from(high & 4095) - origin_y).min(HEIGHT as i64 - 1),
            ],
        }
    }

    fn empty(self) -> bool {
        self.x[0] > self.x[1] || self.y[0] > self.y[1]
    }

    fn intersect(self, other: Self) -> Self {
        Self {
            x: [self.x[0].max(other.x[0]), self.x[1].min(other.x[1])],
            y: [self.y[0].max(other.y[0]), self.y[1].min(other.y[1])],
        }
    }
}

impl Renderer {
    pub fn draw(
        &mut self,
        state: &State,
        primitive: Primitive,
        vertices: &[Vertex],
        memory: &impl Memory,
    ) -> (u64, bool) {
        let bounds = Bounds::scissor(state);
        if bounds.empty() {
            return (0, false);
        }
        let mut shapes = Vec::new();
        transform(state, primitive, vertices, &mut shapes);
        if shapes.is_empty() {
            return (0, false);
        }
        let draw = Draw::prepare(state, bounds, &self.combiner, &self.texture, memory);
        let range_adjustment = state.bp(0xec) & 1 != 0 && !self.fog_range_reported;
        self.fog_range_reported |= range_adjustment;
        let buffer = self.pixels_mut();
        let pixels = shapes
            .into_iter()
            .map(|shape| draw.raster(shape, buffer))
            .sum();
        (pixels, range_adjustment)
    }
}

impl Draw {
    fn prepare(
        state: &State,
        bounds: Bounds,
        regs: &Registers,
        tmem: &[u8],
        memory: &impl Memory,
    ) -> Self {
        let combiner = Combiner::new(&|register| state.bp(register), regs);
        let lookup_count = ((state.bp(0) >> 16) & 7).min(4) as usize;
        let mut lookups = [None; 4];
        let mut indirect = [Indirect::default(); 16];
        let mut maps = std::array::from_fn(|_| None);
        let mut coord_mask = 0;
        let mut lod_mask = 0;
        let mut prepare_texture = |map: usize, coord: usize| {
            let sampler =
                maps[map].get_or_insert_with(|| Sampler::prepare(state, map, tmem, memory));
            coord_mask |= 1 << coord;
            if sampler.needs_derivatives() {
                lod_mask |= 1 << coord;
            }
        };
        for (i, slot) in indirect.iter_mut().enumerate().take(combiner.stages()) {
            let input = combiner.stage_input(i);
            *slot = Indirect::new(state, i, lookup_count);
            if input.enabled {
                prepare_texture(input.map as usize, input.coordinate as usize);
            }
            if let Some(index) = slot.lookup {
                let lookup = *lookups[index].get_or_insert_with(|| Lookup::new(state, index));
                prepare_texture(lookup.map, lookup.coord);
            }
        }
        for i in 0..combiner.stages() - 1 {
            if indirect[i + 1].adds_previous() {
                coord_mask |= 1 << combiner.stage_input(i).coordinate;
            }
        }

        let sizes = state.bp(0x22);
        let size_offset = |shift| {
            [0.0, 0.0625, 0.125, 0.25, 0.5, 1.0, 0.0, 0.0][((sizes >> shift) & 7u32) as usize]
        };
        let coords = std::array::from_fn(|i| {
            let s = state.bp(0x30 + 2 * i as u8);
            let t = state.bp(0x31 + 2 * i as u8);
            Coordinate {
                scale: [f64::from((s & 65535) + 1), f64::from((t & 65535) + 1)],
                line_offset: if s & (1 << 18) != 0 {
                    size_offset(16)
                } else {
                    0.0
                },
                point_offset: if s & (1 << 19) != 0 {
                    size_offset(19)
                } else {
                    0.0
                },
            }
        });
        let early_z = state.bp(0x43) & 64 != 0;
        Self {
            bounds,
            coords,
            coord_mask,
            lod_mask,
            indirect,
            lookups,
            maps,
            combiner,
            z_mode: state.bp(0x40),
            early_z,
            z_texture: if early_z { 0 } else { state.bp(0xf5) },
            z_offset: state.bp(0xf4),
            alpha: state.bp(0xf3),
            fog: Fog::new(std::array::from_fn(|i| state.bp(0xee + i as u8))),
            colour: state.bp(0x41),
            destination_alpha: state.bp(0x42),
            format: Format::from_bp(state),
            line_width: (sizes & 255) as f32 / 6.0,
            point_width: (sizes >> 8 & 255) as f32 / 6.0,
        }
    }

    fn raster(&self, shape: Shape, buffer: &mut [Pixel]) -> u64 {
        match shape {
            Shape::Triangle(points) => {
                self.triangle(points.map(RasterVertex::from), false, false, buffer)
            }
            Shape::Line([a, b]) if self.line_width != 0.0 => {
                let half = self.line_width * 0.5;
                let [x, y] = if (a.x - b.x).abs() > (a.y - b.y).abs() {
                    [0.0, half]
                } else {
                    [half, 0.0]
                };
                self.quad(
                    [
                        RasterVertex::offset(a, -x, -y, [0.0, 0.0]),
                        RasterVertex::offset(b, -x, -y, [0.0, 0.0]),
                        RasterVertex::offset(b, x, y, [1.0, 1.0]),
                        RasterVertex::offset(a, x, y, [1.0, 1.0]),
                    ],
                    true,
                    buffer,
                )
            }
            Shape::Point(p) if self.point_width != 0.0 => {
                let h = self.point_width * 0.5;
                self.quad(
                    [
                        RasterVertex::offset(p, -h, -h, [0.0, 0.0]),
                        RasterVertex::offset(p, h, -h, [1.0, 0.0]),
                        RasterVertex::offset(p, h, h, [1.0, 1.0]),
                        RasterVertex::offset(p, -h, h, [0.0, 1.0]),
                    ],
                    false,
                    buffer,
                )
            }
            _ => 0,
        }
    }

    fn quad(&self, [a, b, c, d]: [RasterVertex; 4], line: bool, buffer: &mut [Pixel]) -> u64 {
        self.triangle([a, b, c], line, !line, buffer)
            + self.triangle([a, c, d], line, !line, buffer)
    }

    fn triangle(
        &self,
        mut vertices: [RasterVertex; 3],
        line: bool,
        point: bool,
        buffer: &mut [Pixel],
    ) -> u64 {
        let mut fixed = vertices.map(|v| [fixed_screen(v.point.x), fixed_screen(v.point.y)]);
        let area = Edge::new(fixed[0], fixed[1]).at(fixed[2]);
        if area == 0 {
            return 0;
        }
        if area < 0 {
            vertices.swap(1, 2);
            fixed.swap(1, 2);
        }
        let axis_bounds = |i: usize| {
            let [a, b, c] = fixed.map(|v| v[i]);
            [
                (a.min(b).min(c) + 7).div_euclid(SUBPIXELS),
                (a.max(b).max(c) - 8).div_euclid(SUBPIXELS),
            ]
        };
        let bounds = self.bounds.intersect(Bounds {
            x: axis_bounds(0),
            y: axis_bounds(1),
        });
        if bounds.empty() {
            return 0;
        }
        let edges = [
            Edge::new(fixed[1], fixed[2]),
            Edge::new(fixed[2], fixed[0]),
            Edge::new(fixed[0], fixed[1]),
        ];
        let planes = Planes::new(vertices, edges, area.abs(), self, line, point);
        let mut count = 0;
        for y in (bounds.y[0] & !1..=bounds.y[1]).step_by(2) {
            let spans = [y, y + 1].map(|row| {
                if row < bounds.y[0] || row > bounds.y[1] {
                    return [WIDTH as i64, -1];
                }
                let mut span = bounds.x;
                for edge in edges {
                    edge.clip_span(row, &mut span);
                }
                if span[0] <= span[1] {
                    span
                } else {
                    [WIDTH as i64, -1]
                }
            });
            let first = spans[0][0].min(spans[1][0]) & !1;
            let last = spans[0][1].max(spans[1][1]);
            for x in (first..=last).step_by(2) {
                let lod = planes.lods(x as f64, y as f64, self.lod_mask);
                for (row, span) in spans.into_iter().enumerate() {
                    let py = y as usize + row;
                    for px in span[0].max(x)..=span[1].min(x + 1) {
                        let pixel = &mut buffer[py * WIDTH + px as usize];
                        count += u64::from(self.shade(pixel, &planes, px as f64, py as f64, &lod));
                    }
                }
            }
        }
        count
    }

    fn shade(
        &self,
        pixel: &mut Pixel,
        planes: &Planes,
        x: f64,
        y: f64,
        lod: &[[i32; 2]; 8],
    ) -> bool {
        let mut z = planes.z.at(x, y).clamp(0.0, f64::from(Z24)) as u32;
        if self.early_z && !pixel.depth_test(self.format, self.z_mode, z) {
            return false;
        }
        let mut coordinates = [[0; 2]; 8];
        for i in enabled(self.coord_mask) {
            coordinates[i] = planes.coords[i].at(x, y).map(fixed_texture);
        }
        let indirect = self.lookups.map(|lookup| {
            let Some(lookup) = lookup else { return [0; 3] };
            let st = std::array::from_fn(|i| coordinates[lookup.coord][i] >> lookup.shift[i]);
            let texel = self.sample(
                lookup.map,
                st,
                lod[lookup.coord][0]
                    .saturating_sub(lookup.shift[0] as i32 * 16)
                    .max(lod[lookup.coord][1].saturating_sub(lookup.shift[1] as i32 * 16)),
            );
            [texel[3], texel[2], texel[1]]
        });
        let mut texels = [[255; 4]; 16];
        let mut bumps = [0; 16];
        let mut previous = [0; 2];
        for i in 0..self.combiner.stages() {
            let input = self.combiner.stage_input(i);
            let coord = input.coordinate as usize;
            let command = self.indirect[i];
            let mut st = coordinates[coord];
            if command.active {
                let values = command.lookup.map_or([0; 3], |index| indirect[index]);
                (st, bumps[i]) = command.apply(st, previous, values);
            }
            previous = st;
            if input.enabled {
                texels[i] = self.sample(input.map as usize, st, lod[coord][0].max(lod[coord][1]));
            }
        }
        let raster = planes.colours.map(|rgba| rgba.map(|v| v.at(x, y) as u8));
        let mut rgba = self.combiner.run(raster, &texels, &bumps);
        if !alpha_test(self.alpha, rgba[3]) {
            return false;
        }
        if !self.early_z {
            let last = texels[self.combiner.stages() - 1];
            let op = (self.z_texture >> 2) & 3;
            if matches!(op, 1 | 2) && self.z_texture & 3 != 3 {
                let [r, g, b, a] = last;
                let depth = match self.z_texture & 3 {
                    0 => u32::from(a),
                    1 => u32::from(u16::from_be_bytes([a, r])),
                    _ => u32::from_be_bytes([0, r, g, b]),
                };
                z = (depth + self.z_offset + if op == 1 { z } else { 0 }) & Z24;
            }
            if !pixel.depth_test(self.format, self.z_mode, z) {
                return false;
            }
        }
        if self.format != Format::Depth && self.colour & 24 != 0 {
            let [r, g, b, _] = rgba;
            rgba[..3].copy_from_slice(&self.fog.apply(z, [r, g, b]));
            let colour = output(
                self.colour,
                self.destination_alpha,
                rgba,
                pixel.colour(self.format),
            );
            pixel.write_colour(self.format, colour, self.colour);
        }
        true
    }

    fn sample(&self, map: usize, st: [i32; 2], lod: i32) -> [u8; 4] {
        self.maps[map]
            .as_ref()
            .map_or([0; 4], |sampler| sampler.sample(st, lod))
    }
}

fn enabled(mut mask: u8) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let i = mask.trailing_zeros();
        mask &= mask - 1;
        Some(i as usize)
    })
}

#[derive(Clone, Copy)]
struct RasterVertex {
    point: Point,
    across: [f64; 2],
}

impl From<Point> for RasterVertex {
    fn from(point: Point) -> Self {
        Self {
            point,
            across: [0.0; 2],
        }
    }
}

impl RasterVertex {
    fn offset(mut point: Point, x: f32, y: f32, across: [f64; 2]) -> Self {
        point.x += x;
        point.y += y;
        Self { point, across }
    }
}

fn fixed_screen(v: f32) -> i64 {
    // Bound edge products even when a malformed viewport gives huge screen coordinates.
    (f64::from(v) * SUBPIXELS as f64)
        .round()
        .clamp(-(1 << 28) as f64, (1 << 28) as f64) as i64
}

fn fixed_texture(v: f64) -> i32 {
    let fixed = (v * 128.0).floor();
    if (-8_388_608.0..8_388_608.0).contains(&fixed) {
        fixed as i32
    } else {
        signed24((fixed % 16_777_216.0) as i32)
    }
}

#[derive(Clone, Copy)]
struct Edge {
    dx: i64,
    dy: i64,
    start: i64,
    bias: i64,
}

impl Edge {
    fn new([x, y]: [i64; 2], [end_x, end_y]: [i64; 2]) -> Self {
        let dx = y - end_y;
        let dy = end_x - x;
        Self {
            dx,
            dy,
            start: -dx * x - dy * y,
            bias: if dx > 0 || (dx == 0 && dy > 0) { 0 } else { -1 },
        }
    }

    fn at(self, [x, y]: [i64; 2]) -> i64 {
        self.start + self.dx * x + self.dy * y
    }

    fn clip_span(self, y: i64, span: &mut [i64; 2]) {
        let constant = self.at([8, y * SUBPIXELS + 8]) + self.bias;
        let slope = self.dx * SUBPIXELS;
        match slope.cmp(&0) {
            std::cmp::Ordering::Greater => span[0] = span[0].max(-constant.div_euclid(slope)),
            std::cmp::Ordering::Less => span[1] = span[1].min(constant.div_euclid(-slope)),
            std::cmp::Ordering::Equal if constant < 0 => *span = [1, 0],
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Plane {
    start: f64,
    dx: f64,
    dy: f64,
}

impl Plane {
    fn at(self, x: f64, y: f64) -> f64 {
        self.start + self.dx * x + self.dy * y
    }
}

#[derive(Clone, Copy, Default)]
struct TexPlanes {
    uvq: [Plane; 3],
    w: Plane,
    across: [Plane; 2],
}

impl TexPlanes {
    fn at(self, x: f64, y: f64) -> [f64; 2] {
        let q = self.uvq[2].at(x, y);
        let denominator = if q != 0.0 { q } else { self.w.at(x, y) };
        std::array::from_fn(|i| self.uvq[i].at(x, y) / denominator + self.across[i].at(x, y))
    }

    fn lod(self, x: f64, y: f64) -> [i32; 2] {
        let origin = self.at(x, y);
        let right = self.at(x + 1.0, y);
        let down = self.at(x, y + 1.0);
        std::array::from_fn(|i| {
            let rho = (right[i] - origin[i])
                .abs()
                .max((down[i] - origin[i]).abs());
            (rho.log2() * 16.0).floor() as i32
        })
    }
}

struct Planes {
    z: Plane,
    colours: [[Plane; 4]; 2],
    coords: [TexPlanes; 8],
}

impl Planes {
    fn new(
        vertices: [RasterVertex; 3],
        edges: [Edge; 3],
        area: i64,
        draw: &Draw,
        line: bool,
        point: bool,
    ) -> Self {
        let inv_area = 1.0 / area as f64;
        let plane = |values: [f64; 3]| {
            let weighted = |a: i64, b: i64| {
                ((values[0] - values[2]) * a as f64 + (values[1] - values[2]) * b as f64) * inv_area
            };
            Plane {
                start: values[2] + weighted(edges[0].at([8, 8]), edges[1].at([8, 8])),
                dx: weighted(edges[0].dx * SUBPIXELS, edges[1].dx * SUBPIXELS),
                dy: weighted(edges[0].dy * SUBPIXELS, edges[1].dy * SUBPIXELS),
            }
        };
        let points = vertices.map(|v| v.point);
        let reciprocal_w = points.map(|p| f64::from(p.w).recip());
        let mut coords = [TexPlanes::default(); 8];
        for i in enabled(draw.coord_mask) {
            let config = draw.coords[i];
            let offset = if line {
                config.line_offset
            } else if point {
                config.point_offset
            } else {
                0.0
            };
            let [s, t] = config.scale;
            coords[i] = TexPlanes {
                uvq: std::array::from_fn(|j| {
                    let scale = [s, t, 1.0][j];
                    plane(std::array::from_fn(|k| {
                        f64::from(points[k].textures[i][j]) * reciprocal_w[k] * scale
                    }))
                }),
                w: plane(reciprocal_w),
                across: std::array::from_fn(|j| plane(vertices.map(|v| v.across[j] * offset))),
            };
        }
        Self {
            z: plane(points.map(|p| f64::from(p.z))),
            colours: std::array::from_fn(|i| {
                std::array::from_fn(|j| plane(points.map(|p| f64::from(p.colours[i][j]))))
            }),
            coords,
        }
    }

    fn lods(&self, x: f64, y: f64, mask: u8) -> [[i32; 2]; 8] {
        let mut values = [[0; 2]; 8];
        for i in enabled(mask) {
            values[i] = self.coords[i].lod(x, y);
        }
        values
    }
}
