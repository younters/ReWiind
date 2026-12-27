//! The moving pictures on the tiles (spec 07, tile contents): the animated icon of a title's own
//! `opening.bnr`. A tile puts an effect slot over its still; [`Mover`], the window's compositor,
//! fills the slots inside Rune's own pass, one textured quad for each piece of the picture.
//! Textures go to the GPU once, and nothing here lays the page out again.
use super::State;
use alchemii_disc::icon::blend::{BENDS, COORDS, MAPS, MATRICES, Mix, STAGES};
use alchemii_disc::icon::{Icon, Quad, Texture};
use rune::compose::{Compositor, CpuFrame, DeviceKey, Frame};
use rune::render::KIND_EFFECT;
use rune::{El, effect, wgpu};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A tile's picture from the game's own disc, or from its cover.
pub struct TilePicture {
    /// Opaque RGBA rows, of `cover::SIZE` for a tile.
    pub still: Vec<u8>,
    /// The icon it is a still of, when that moves, and the frame it shows.
    pub icon: Option<(Icon, f32)>,
}

impl PartialEq for TilePicture {
    /// Pictures are made once and shared.
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

/// Animation frames in a second.
const RATE: f64 = 60.;
/// The longest step between two frames: a pause goes on where it stopped.
const LONGEST: f64 = 0.1;
/// The effect slots' first tag; each tile has its own.
const MARK: u32 = 0x7469_0000;
/// The open game's banner's.
const BANNER: u32 = 0x7468_0000;
/// Drawn frames after which the textures of a picture no longer shown go.
const KEPT: u64 = 300;
/// Floats in one instance.
const FLOATS: usize = 48;
/// Vectors of four that a piece with colour stages has besides, and the bytes they take: such
/// blocks start at multiples of 256.
const VECTORS: usize = 1 + MAPS + 2 * COORDS + 4 + 4 + 2 * MATRICES + BENDS + STAGES;
const BLOCK: usize = (VECTORS * 16).next_multiple_of(256);

/// The slot over the still of a tile (counted from 0), when its picture moves.
pub(super) fn slot(s: &State, tile: usize, size: [f32; 2], on_page: bool) -> Option<El> {
    let picture = s.tiles.get(tile)?.picture.as_ref()?;
    over(s, picture, MARK + u32::try_from(tile).ok()?, size, on_page)
}

/// The slot over the still of the open game's banner.
pub(super) fn banner_slot(s: &State, size: [f32; 2]) -> Option<El> {
    over(s, s.open.as_ref()?.picture()?, BANNER, size, true)
}

fn over(s: &State, picture: &TilePicture, mark: u32, [w, h]: [f32; 2], front: bool) -> Option<El> {
    picture.icon.as_ref()?;
    if crate::theme::still() {
        return None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let covered = s.handoff.busy();
    #[cfg(target_arch = "wasm32")]
    let covered = false;
    let runs =
        front && !covered && !s.playing && !s.hidden.load(Ordering::Relaxed) && s.panel.is_none();
    Some(
        effect(mark)
            .effect_data([if runs { 1. } else { 0. }, 0., 0., 0.])
            .absolute(0., 0.)
            .size(w, h),
    )
}

/// The picture for a slot.
fn of(s: &State, mark: u32) -> Option<&Arc<TilePicture>> {
    if mark == BANNER {
        return s.open.as_ref()?.picture();
    }
    let tile = mark.checked_sub(MARK)?;
    s.tiles.get(tile as usize)?.picture.as_ref()
}

/// Draws the moving pictures. Rune draws everything else.
pub(super) struct Mover {
    /// Whether the window is hidden, minimised or covered.
    hidden: Arc<AtomicBool>,
    gpu: Option<(DeviceKey, Gpu)>,
    /// By the address of the picture, which its entry keeps alive.
    shown: HashMap<usize, Shown>,
    frame: u64,
    moving: bool,
    drew: bool,
}

struct Shown {
    picture: Arc<TilePicture>,
    /// How long it has moved, in seconds.
    time: f64,
    /// The last frame it was drawn in.
    seen: u64,
    /// Goes as soon as it is off the screen.
    passing: bool,
    textures: Option<Textures>,
}

/// One visible slot of a frame.
struct Slot {
    mark: u32,
    key: usize,
    rect: [f32; 4],
    clip: [f32; 4],
    radius: f32,
}

impl Mover {
    pub fn new(hidden: Arc<AtomicBool>) -> Self {
        Mover {
            hidden,
            gpu: None,
            shown: HashMap::new(),
            frame: 0,
            moving: false,
            drew: false,
        }
    }

    /// The slots to fill, after moving their pictures on by `dt` seconds.
    fn slots(&mut self, f: &mut Frame<'_, State>) -> Vec<Slot> {
        let dt = f.dt.clamp(0., LONGEST);
        let mut slots = Vec::new();
        self.moving = false;
        let (width, height) = (f.size.0 as f32, f.size.1 as f32);
        for instance in f.rt.instances() {
            if instance.params[1] != KIND_EFFECT {
                continue;
            }
            let mark = instance.border[0] as u32 | (instance.border[1] as u32) << 16;
            let Some(picture) = of(&f.rt.state, mark) else {
                continue;
            };
            let ([x, y, w, h], clip) = (instance.rect, instance.clip);
            let seen = |low: f32, size: f32, from: f32, to: f32, all: f32| {
                low < to.min(all) && low + size > from.max(0.)
            };
            if !seen(x, w, clip[0], clip[2], width) || !seen(y, h, clip[1], clip[3], height) {
                continue;
            }
            let key = Arc::as_ptr(picture) as usize;
            let shown = self.shown.entry(key).or_insert_with(|| Shown {
                picture: picture.clone(),
                time: 0.,
                seen: 0,
                passing: mark == BANNER,
                textures: None,
            });
            // Two tiles may share a picture, which still moves once.
            if instance.uv[0] > 0. {
                self.moving = true;
                if shown.seen != self.frame && shown.textures.is_some() {
                    shown.time += dt;
                }
            }
            shown.seen = self.frame;
            slots.push(Slot {
                mark,
                key,
                rect: instance.rect,
                clip,
                radius: f32::from_bits(instance.fade[3]).abs(),
            });
        }
        slots
    }
}

impl Compositor<State> for Mover {
    fn render(&mut self, f: &mut Frame<'_, State>) {
        self.frame += 1;
        let slots = self.slots(f);
        let frame = self.frame;
        self.shown
            .retain(|_, shown| shown.seen + if shown.passing { 1 } else { KEPT } > frame);
        self.drew = !slots.is_empty();
        if slots.is_empty() {
            return f.draw_ui();
        }
        let (device, queue, key) = (f.device, f.queue, f.device_key());
        if self.gpu.as_ref().is_none_or(|(known, _)| *known != key) {
            self.release_gpu();
        }
        let (_, gpu) = self
            .gpu
            .get_or_insert_with(|| (key, Gpu::new(device, queue)));
        // One picture's textures a frame: a full page never holds up its first frame.
        if let Some(shown) = slots
            .iter()
            .find(|slot| self.shown[&slot.key].textures.is_none())
            .and_then(|slot| self.shown.get_mut(&slot.key))
            && let Some((icon, _)) = &shown.picture.icon
        {
            shown.textures = Some(Textures::new(device, queue, icon));
        }
        let window = [f.size.0 as f32, f.size.1 as f32];
        let mut list = List::new(window, f.srgb_blend());
        let mut drawn = Vec::new();
        for slot in &slots {
            let shown = &self.shown[&slot.key];
            if let (Some((icon, start)), Some(_)) = (&shown.picture.icon, &shown.textures) {
                let at = icon.repeated(f64::from(*start) + shown.time * RATE);
                let quads = icon.quads(at, [slot.rect[2], slot.rect[3]]);
                let start = list.add(slot, &quads, icon.textures());
                drawn.push((slot.mark, slot.key, start, quads));
            }
        }
        gpu.fill(device, &list);
        if let Some(buffer) = &gpu.buffer {
            f.write_buffer(buffer, 0, &list.bytes);
        }
        if let Some((buffer, _)) = &gpu.mixes {
            f.write_buffer(buffer, 0, &list.mixes);
        }
        let clear = f.rt.clear_color();
        f.prepare_ui();
        f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
            let Some((_, key, start, quads)) = drawn.iter().find(|one| one.0 == site.mark) else {
                return;
            };
            let Some(textures) = self.shown.get(key).and_then(|one| one.textures.as_ref()) else {
                return;
            };
            // A layer is a part of the window.
            let shifted = site.origin != [0.; 2];
            if shifted {
                let [x, y] = site.origin.map(|at| -at);
                pass.set_viewport(x, y, window[0], window[1], 0., 1.);
            }
            gpu.draw(device, pass, site.format, textures, *start, quads);
            if shifted {
                pass.set_viewport(0., 0., site.size[0] as f32, site.size[1] as f32, 0., 1.);
            }
        });
    }

    // The still under each slot stands in.
    fn supports_cpu(&self) -> bool {
        true
    }

    fn render_cpu(&mut self, f: &mut CpuFrame<'_, State>) {
        f.draw_ui().ok();
    }

    fn release_gpu(&mut self) {
        self.gpu = None;
        for shown in self.shown.values_mut() {
            shown.textures = None;
        }
    }

    fn animating(&self) -> bool {
        self.moving && !self.hidden.load(Ordering::Relaxed)
    }

    fn draws_own(&self) -> bool {
        self.drew
    }
}

/// The instances of one frame.
struct List {
    bytes: Vec<u8>,
    count: u32,
    /// The blocks of the pieces with colour stages.
    mixes: Vec<u8>,
    window: [f32; 2],
    /// Whether the target takes encoded colours, which it then blends as they are.
    encoded: bool,
}

impl List {
    fn new(window: [f32; 2], encoded: bool) -> Self {
        List {
            bytes: Vec::new(),
            count: 0,
            mixes: Vec::new(),
            window,
            encoded,
        }
    }

    /// Adds white and then `quads` over a slot, and says where they and their blocks start.
    fn add(&mut self, slot: &Slot, quads: &[Quad], textures: &[Texture]) -> [u32; 2] {
        let start = [self.count, (self.mixes.len() / BLOCK) as u32];
        for mix in quads.iter().filter_map(|quad| quad.mix.as_ref()) {
            block(mix, textures, &mut self.mixes);
        }
        let [x, y, w, h] = slot.rect;
        let white = Quad {
            place: [w, 0., 0., h, 0., 0.],
            texture: None,
            wrap: [0; 2],
            uv: [[0.; 2]; 4],
            colors: [[1.; 4]; 4],
            black: [0.; 4],
            white: [1.; 4],
            adds: false,
            mix: None,
        };
        for quad in std::iter::once(&white).chain(quads) {
            let [a, b, c, d, e, f] = quad.place;
            let flag = |on: bool| if on { 1. } else { 0. };
            let values: [[f32; 4]; FLOATS / 4] = [
                [a, b, c, d],
                [e + x, f + y, self.window[0], self.window[1]],
                [quad.uv[0][0], quad.uv[0][1], quad.uv[2][0], quad.uv[2][1]],
                [quad.uv[1][0], quad.uv[1][1], quad.uv[3][0], quad.uv[3][1]],
                quad.colors[0],
                quad.colors[1],
                quad.colors[2],
                quad.colors[3],
                quad.black,
                quad.white,
                slot.clip,
                [slot.radius, flag(quad.adds), flag(self.encoded), 0.],
            ];
            for value in values.as_flattened() {
                self.bytes.extend(value.to_le_bytes());
            }
            self.count += 1;
        }
        start
    }
}

/// One piece's block, as `Block` in the shader.
fn block(mix: &Mix, textures: &[Texture], out: &mut Vec<u8>) {
    let start = out.len();
    let mut add = |values: &[[f32; 4]], room: usize| {
        for n in 0..room {
            for value in values.get(n).copied().unwrap_or_default() {
                out.extend(value.to_le_bytes());
            }
        }
    };
    let stages = &mix.stages;
    let whole = |values: [u32; 4]| values.map(f32::from_bits);
    let swaps = u32::from_le_bytes(stages.swaps);
    add(
        &[whole([
            stages.list.len() as u32,
            swaps,
            stages.solid.into(),
            0,
        ])],
        1,
    );
    let sizes = mix.maps.iter().map(|&(texture, _)| {
        let [w, h] = textures[texture].size.map(|side| side as f32);
        [w, h, 0., 0.]
    });
    add(&sizes.collect::<Vec<_>>(), MAPS);
    let coords = mix
        .coords
        .iter()
        .flat_map(|[a, b, c, d]| [[a[0], a[1], b[0], b[1]], [c[0], c[1], d[0], d[1]]]);
    add(&coords.collect::<Vec<_>>(), 2 * COORDS);
    let [first, second, third] = mix.registers;
    add(&[[0.; 4], first, second, third], 4);
    add(&mix.constants, 4);
    let rows = mix
        .matrices
        .as_flattened()
        .iter()
        .map(|&[a, b, c]| [a, b, c, 0.]);
    add(&rows.collect::<Vec<_>>(), 2 * MATRICES);
    let bends = stages.bends.iter().map(|bend| {
        [
            bend.coord as f32,
            bend.map as f32,
            bend.scale[0],
            bend.scale[1],
        ]
    });
    add(&bends.collect::<Vec<_>>(), BENDS);
    let list =
        stages.list.iter().map(|stage| {
            whole([0, 4, 8, 12].map(|at| {
                u32::from_le_bytes([stage[at], stage[at + 1], stage[at + 2], stage[at + 3]])
            }))
        });
    add(&list.collect::<Vec<_>>(), STAGES);
    out.resize(start + BLOCK, 0);
}

/// Where a piece is and how it ends up in the window, for both of its kinds.
const SHARED: &str = r#"

struct In {
    @builtin(vertex_index) corner: u32,
    @location(0) axes: vec4<f32>,
    @location(1) at: vec4<f32>,
    @location(2) left: vec4<f32>,
    @location(3) right: vec4<f32>,
    @location(4) top_left: vec4<f32>,
    @location(5) top_right: vec4<f32>,
    @location(6) bottom_left: vec4<f32>,
    @location(7) bottom_right: vec4<f32>,
    @location(8) black: vec4<f32>,
    @location(9) white: vec4<f32>,
    @location(10) clip: vec4<f32>,
    @location(11) more: vec4<f32>,
}

struct Out {
    @builtin(position) position: vec4<f32>,
    // Along the top and along the bottom edge; `place.z` says how far between them.
    @location(0) uv: vec4<f32>,
    @location(1) top: vec4<f32>,
    @location(2) bottom: vec4<f32>,
    @location(3) place: vec3<f32>,
    @location(4) @interpolate(flat) black: vec4<f32>,
    @location(5) @interpolate(flat) span: vec4<f32>,
    @location(6) @interpolate(flat) clip: vec4<f32>,
    @location(7) @interpolate(flat) more: vec4<f32>,
}

@vertex
fn vs(in: In) -> Out {
    let u = f32(in.corner & 1u);
    let v = f32(in.corner >> 1u);
    let at = in.axes.xy * u + in.axes.zw * v + in.at.xy;
    var out: Out;
    out.position = vec4<f32>(at.x / in.at.z * 2.0 - 1.0, 1.0 - at.y / in.at.w * 2.0, 0.0, 1.0);
    out.uv = mix(in.left, in.right, u);
    out.top = mix(in.top_left, in.top_right, u);
    out.bottom = mix(in.bottom_left, in.bottom_right, u);
    out.place = vec3<f32>(at, v);
    out.black = in.black;
    out.span = in.white - in.black;
    out.clip = in.clip;
    out.more = in.more;
    return out;
}

fn finished(in: Out, color: vec4<f32>) -> vec4<f32> {
    // The tile's rounded corners.
    let middle = (in.clip.xy + in.clip.zw) * 0.5;
    let inner = (in.clip.zw - in.clip.xy) * 0.5 - vec2<f32>(in.more.x);
    let past = abs(in.place.xy - middle) - inner;
    let far = length(max(past, vec2<f32>(0.0))) + min(max(past.x, past.y), 0.0) - in.more.x;
    let alpha = color.a * clamp(0.5 - far, 0.0, 1.0);
    let line = select(pow((color.rgb + 0.055) / 1.055, vec3<f32>(2.4)), color.rgb / 12.92, color.rgb <= vec3<f32>(0.04045));
    let rgb = select(line, color.rgb, in.more.z > 0.5);
    // Without its own alpha a colour adds to what is there.
    return vec4<f32>(rgb * alpha, alpha * (1.0 - in.more.y));
}
"#;

/// A piece with one texture.
const PLAIN: &str = r#"
@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var filtering: sampler;

@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    let texel = textureSample(picture, filtering, mix(in.uv.xy, in.uv.zw, in.place.z));
    let zero = vec4<f32>(0.0);
    let one = vec4<f32>(1.0);
    let shade = clamp(in.black + in.span * texel, zero, one);
    return finished(in, clamp(shade * mix(in.top, in.bottom, in.place.z), zero, one));
}
"#;

/// A piece with colour stages: `Mix::shade` for every pixel.
const MIXED: &str = r#"
@group(0) @binding(0) var map0: texture_2d<f32>;
@group(0) @binding(1) var way0: sampler;
@group(0) @binding(2) var map1: texture_2d<f32>;
@group(0) @binding(3) var way1: sampler;
@group(0) @binding(4) var map2: texture_2d<f32>;
@group(0) @binding(5) var way2: sampler;
@group(0) @binding(6) var map3: texture_2d<f32>;
@group(0) @binding(7) var way3: sampler;
@group(0) @binding(8) var map4: texture_2d<f32>;
@group(0) @binding(9) var way4: sampler;
@group(0) @binding(10) var map5: texture_2d<f32>;
@group(0) @binding(11) var way5: sampler;
@group(0) @binding(12) var map6: texture_2d<f32>;
@group(0) @binding(13) var way6: sampler;
@group(0) @binding(14) var map7: texture_2d<f32>;
@group(0) @binding(15) var way7: sampler;

struct Block {
    // How many stages, the swap tables, whether it covers whatever its alpha.
    counts: vec4<u32>,
    sizes: array<vec4<f32>, 8>,
    // For each coordinate the top corners, then the bottom ones.
    coords: array<vec4<f32>, 16>,
    kept: array<vec4<f32>, 4>,
    constants: array<vec4<f32>, 4>,
    matrices: array<vec4<f32>, 6>,
    // Coordinate, map, scale.
    bends: array<vec4<f32>, 4>,
    stages: array<vec4<u32>, 16>,
}
@group(1) @binding(0) var<uniform> block: Block;

fn sampled(map: u32, at: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    switch map {
        case 0u: { return textureSampleGrad(map0, way0, at, dx, dy); }
        case 1u: { return textureSampleGrad(map1, way1, at, dx, dy); }
        case 2u: { return textureSampleGrad(map2, way2, at, dx, dy); }
        case 3u: { return textureSampleGrad(map3, way3, at, dx, dy); }
        case 4u: { return textureSampleGrad(map4, way4, at, dx, dy); }
        case 5u: { return textureSampleGrad(map5, way5, at, dx, dy); }
        case 6u: { return textureSampleGrad(map6, way6, at, dx, dy); }
        default: { return textureSampleGrad(map7, way7, at, dx, dy); }
    }
}

// One of the bytes of a word.
fn part(word: u32, n: u32) -> u32 {
    return (word >> (8u * n)) & 255u;
}

fn swapped(color: vec4<f32>, table: u32) -> vec4<f32> {
    let order = part(block.counts.y, table & 3u);
    return vec4<f32>(color[order & 3u], color[(order >> 2u) & 3u], color[(order >> 4u) & 3u], color[(order >> 6u) & 3u]);
}

fn constant_color(which: u32) -> vec3<f32> {
    if which < 8u {
        return vec3<f32>(f32(8u - which) / 8.0);
    }
    if which >= 16u {
        let one = block.constants[which & 3u];
        return vec3<f32>(one[(which - 16u) >> 2u]);
    }
    if which >= 12u {
        return block.constants[which & 3u].rgb;
    }
    return vec3<f32>(0.0);
}

fn constant_alpha(which: u32) -> f32 {
    if which >= 8u && which < 16u {
        return 0.0;
    }
    return constant_color(which).r;
}

// `value` is the sum, `how` the byte with the scale, `ends` the one that limits it.
fn scaled(value: vec4<f32>, how: vec2<u32>, ends: vec2<u32>) -> vec4<f32> {
    let by = vec4<f32>(1.0, 2.0, 4.0, 0.5);
    let color = by[how.x >> 6u];
    let alpha = by[how.y >> 6u];
    let out = value * vec4<f32>(color, color, color, alpha);
    // What a register holds.
    let low = select(vec2<f32>(-1024.0 / 255.0), vec2<f32>(0.0), (ends & vec2<u32>(1u)) == vec2<u32>(1u));
    let high = select(vec2<f32>(1023.0 / 255.0), vec2<f32>(1.0), (ends & vec2<u32>(1u)) == vec2<u32>(1u));
    return clamp(out, low.xxxy, high.xxxy);
}

fn bias(how: u32) -> f32 {
    let which = (how >> 4u) & 3u;
    return select(select(0.0, -0.5, which == 2u), 0.5, which == 1u);
}

@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    let across = mix(in.uv.xy, in.uv.zw, in.place.z).x;
    let down = in.place.z;
    let pane = mix(in.top, in.bottom, down);
    var at: array<vec2<f32>, 8>;
    var dx: array<vec2<f32>, 8>;
    var dy: array<vec2<f32>, 8>;
    for (var n = 0u; n < 8u; n++) {
        let top = block.coords[2u * n];
        let bottom = block.coords[2u * n + 1u];
        let one = mix(mix(top.xy, top.zw, across), mix(bottom.xy, bottom.zw, across), down);
        at[n] = one;
        dx[n] = dpdx(one);
        dy[n] = dpdy(one);
    }
    var kept: array<vec4<f32>, 4>;
    for (var n = 0u; n < 4u; n++) {
        kept[n] = block.kept[n];
    }
    for (var n = 0u; n < block.counts.x; n++) {
        let stage = block.stages[n];
        let coord = part(stage.x, 0u) & 7u;
        let channel = part(stage.x, 1u);
        let map = part(stage.x, 2u);
        let swaps = part(stage.x, 3u);
        var texel = vec4<f32>(1.0);
        if map != 255u {
            var place = at[coord];
            let how = part(stage.w, 1u);
            let matrix = how >> 3u;
            if matrix != 0u {
                let bend = block.bends[part(stage.w, 0u) & 3u];
                let own = u32(bend.x);
                let by = sampled(u32(bend.y), at[own] * bend.zw, dx[own] * bend.zw, dy[own] * bend.zw).abg * 255.0;
                let less = select(vec3<f32>(0.0), vec3<f32>(128.0), (vec3<u32>(how, how >> 1u, how >> 2u) & vec3<u32>(1u)) == vec3<u32>(1u));
                let row = 2u * (matrix - 1u);
                let way = vec2<f32>(dot(block.matrices[row].xyz, by - less), dot(block.matrices[row + 1u].xyz, by - less));
                place += way / block.sizes[map].xy;
            }
            texel = swapped(sampled(map, place, dx[coord], dy[coord]), swaps >> 3u);
        }
        var raster = vec4<f32>(0.0);
        if channel != 255u {
            raster = swapped(pane, swaps >> 1u);
        }
        let color_ends = part(stage.y, 3u);
        let alpha_ends = part(stage.z, 3u);
        var colors: array<vec3<f32>, 16>;
        var alphas: array<f32, 8>;
        for (var k = 0u; k < 4u; k++) {
            colors[2u * k] = kept[k].rgb;
            colors[2u * k + 1u] = vec3<f32>(kept[k].a);
            alphas[k] = kept[k].a;
        }
        colors[8] = texel.rgb;
        colors[9] = vec3<f32>(texel.a);
        colors[10] = raster.rgb;
        colors[11] = vec3<f32>(raster.a);
        colors[12] = vec3<f32>(1.0);
        colors[13] = vec3<f32>(0.5);
        colors[14] = constant_color(color_ends >> 3u);
        colors[15] = vec3<f32>(0.0);
        alphas[4] = texel.a;
        alphas[5] = raster.a;
        alphas[6] = constant_alpha(alpha_ends >> 3u);
        alphas[7] = 0.0;
        let color_from = stage.y & 65535u;
        let alpha_from = stage.z & 65535u;
        let zero = vec4<f32>(0.0);
        let one = vec4<f32>(1.0);
        let a = clamp(vec4<f32>(colors[color_from & 15u], alphas[alpha_from & 7u]), zero, one);
        let b = clamp(vec4<f32>(colors[(color_from >> 4u) & 15u], alphas[(alpha_from >> 4u) & 7u]), zero, one);
        let c = clamp(vec4<f32>(colors[(color_from >> 8u) & 15u], alphas[(alpha_from >> 8u) & 7u]), zero, one);
        let d = vec4<f32>(colors[color_from >> 12u], alphas[(alpha_from >> 12u) & 7u]);
        let how = vec2<u32>(part(stage.y, 2u), part(stage.z, 2u));
        let sign = select(vec2<f32>(1.0), vec2<f32>(-1.0), (how & vec2<u32>(1u)) == vec2<u32>(1u));
        let more = vec2<f32>(bias(how.x), bias(how.y));
        let next = scaled(d + more.xxxy + sign.xxxy * (a + (b - a) * c), how, vec2<u32>(color_ends, alpha_ends));
        let color_to = (color_ends >> 1u) & 3u;
        let alpha_to = (alpha_ends >> 1u) & 3u;
        kept[color_to] = vec4<f32>(next.rgb, kept[color_to].a);
        kept[alpha_to] = vec4<f32>(kept[alpha_to].rgb, next.a);
    }
    var out = clamp(kept[0], vec4<f32>(0.0), vec4<f32>(1.0));
    if block.counts.z != 0u {
        out.a = 1.0;
    }
    return finished(in, out);
}
"#;

/// A shader for one kind of piece.
struct Kind {
    module: wgpu::ShaderModule,
    /// Its textures, each with how it goes on outside.
    layout: wgpu::BindGroupLayout,
    /// By the format of the pass: a layer's differs from the window's.
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
}

impl Kind {
    fn new(device: &wgpu::Device, shader: &str, textures: u32) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("tile pictures"),
            source: wgpu::ShaderSource::Wgsl(format!("{SHARED}{shader}").into()),
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let entries: Vec<_> = (0..textures)
            .flat_map(|n| {
                let texture = wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                };
                let sampler = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering);
                [entry(2 * n, texture), entry(2 * n + 1, sampler)]
            })
            .collect();
        Kind {
            module,
            layout: device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("tile pictures"),
                entries: &entries,
            }),
            pipelines: HashMap::new(),
        }
    }

    fn pipeline(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        block: Option<&wgpu::BindGroupLayout>,
    ) -> &wgpu::RenderPipeline {
        let (module, layout) = (&self.module, &self.layout);
        self.pipelines.entry(format).or_insert_with(|| {
            let layouts: Vec<_> = std::iter::once(layout).chain(block).map(Some).collect();
            pipeline(device, &layouts, module, format)
        })
    }
}

struct Gpu {
    plain: Kind,
    mixed: Kind,
    /// Of a block.
    block: wgpu::BindGroupLayout,
    /// By how they go on outside a texture, across and down.
    samplers: [[wgpu::Sampler; 3]; 3],
    /// Stands in where a piece has no texture.
    blank: wgpu::BindGroup,
    white: wgpu::TextureView,
    buffer: Option<wgpu::Buffer>,
    mixes: Option<(wgpu::Buffer, wgpu::BindGroup)>,
}

impl Gpu {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        wgpu::register_wgsl_compiler();
        let (plain, mixed) = (
            Kind::new(device, PLAIN, 1),
            Kind::new(device, MIXED, MAPS as u32),
        );
        let block = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tile pictures"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let modes = [
            wgpu::AddressMode::ClampToEdge,
            wgpu::AddressMode::Repeat,
            wgpu::AddressMode::MirrorRepeat,
        ];
        let samplers = modes.map(|across| {
            modes.map(|down| {
                device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("tile pictures"),
                    address_mode_u: across,
                    address_mode_v: down,
                    mag_filter: wgpu::FilterMode::Linear,
                    min_filter: wgpu::FilterMode::Linear,
                    ..Default::default()
                })
            })
        });
        let white = Texture {
            size: [1, 1],
            pixels: vec![255; 4],
        };
        let white = upload(device, queue, &white);
        Gpu {
            blank: bind(device, &plain.layout, &[(&white, &samplers[0][0])]),
            plain,
            mixed,
            block,
            samplers,
            white,
            buffer: None,
            mixes: None,
        }
    }

    /// Makes room for a frame's instances and blocks.
    fn fill(&mut self, device: &wgpu::Device, list: &List) {
        let room = |bytes: &[u8], usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("tile pictures"),
                size: (bytes.len() as u64).next_power_of_two(),
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let small = |buffer: Option<&wgpu::Buffer>, bytes: &[u8]| {
            !bytes.is_empty() && buffer.is_none_or(|buffer| buffer.size() < bytes.len() as u64)
        };
        if small(self.buffer.as_ref(), &list.bytes) {
            self.buffer = Some(room(&list.bytes, wgpu::BufferUsages::VERTEX));
        }
        if small(self.mixes.as_ref().map(|mixes| &mixes.0), &list.mixes) {
            let buffer = room(&list.mixes, wgpu::BufferUsages::UNIFORM);
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("tile pictures"),
                layout: &self.block,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &buffer,
                        offset: 0,
                        size: std::num::NonZeroU64::new(BLOCK as u64),
                    }),
                }],
            });
            self.mixes = Some((buffer, group));
        }
    }

    /// Draws a slot's instances, white and then one for each of `quads`. They and their blocks
    /// begin at `start`.
    fn draw(
        &mut self,
        device: &wgpu::Device,
        pass: &mut wgpu::RenderPass<'_>,
        format: wgpu::TextureFormat,
        textures: &Textures,
        [first, mut block]: [u32; 2],
        quads: &[Quad],
    ) {
        let Some(buffer) = &self.buffer else {
            return;
        };
        pass.set_vertex_buffer(0, buffer.slice(..));
        let mut current = None;
        let mut start = 0;
        while start <= quads.len() {
            // The white one comes first and has no texture.
            let quad = |n: usize| n.checked_sub(1).map(|n| &quads[n]);
            let mix = quad(start).and_then(|quad| quad.mix.as_ref());
            if current != Some(mix.is_some()) {
                current = Some(mix.is_some());
                pass.set_pipeline(if mix.is_some() {
                    self.mixed.pipeline(device, format, Some(&self.block))
                } else {
                    self.plain.pipeline(device, format, None)
                });
            }
            let mut end = start + 1;
            if let (Some(mix), Some((_, blocks))) = (mix, &self.mixes) {
                let mut mixed = textures.mixed.borrow_mut();
                let group = mixed.entry(mix.maps.clone()).or_insert_with(|| {
                    let maps: Vec<_> = (0..MAPS)
                        .map(|n| match mix.maps.get(n) {
                            Some(&(texture, wrap)) => {
                                let [across, down] = wraps(wrap);
                                (&textures.views[texture], &self.samplers[across][down])
                            }
                            None => (&self.white, &self.samplers[0][0]),
                        })
                        .collect();
                    bind(device, &self.mixed.layout, &maps)
                });
                pass.set_bind_group(0, &*group, &[]);
                pass.set_bind_group(1, blocks, &[block * BLOCK as u32]);
                block += 1;
            } else {
                let source = |n: usize| {
                    let quad = quad(n)?;
                    Some((quad.texture?, wraps(quad.wrap)))
                };
                let of = source(start);
                while end <= quads.len() && quads[end - 1].mix.is_none() && source(end) == of {
                    end += 1;
                }
                let group = match of {
                    None => &self.blank,
                    Some((n, wrap)) => textures.groups[n][wrap[0]][wrap[1]].get_or_init(|| {
                        let sampler = &self.samplers[wrap[0]][wrap[1]];
                        bind(device, &self.plain.layout, &[(&textures.views[n], sampler)])
                    }),
                };
                pass.set_bind_group(0, group, &[]);
            }
            pass.draw(0..4, first + start as u32..first + end as u32);
            start = end;
        }
    }
}

fn wraps(wrap: [u8; 2]) -> [usize; 2] {
    wrap.map(|wrap| usize::from(wrap.min(2)))
}

fn pipeline(
    device: &wgpu::Device,
    layouts: &[Option<&wgpu::BindGroupLayout>],
    module: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("tile pictures"),
        bind_group_layouts: layouts,
        immediate_size: 0,
    });
    let attributes: Vec<wgpu::VertexAttribute> = (0..FLOATS as u32 / 4)
        .map(|n| wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x4,
            offset: u64::from(n) * 16,
            shader_location: n,
        })
        .collect();
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("tile pictures"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: FLOATS as u64 * 4,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &attributes,
            })],
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    })
}

/// A picture's textures on the GPU.
struct Textures {
    views: Vec<wgpu::TextureView>,
    /// For each texture, by the wrapping it is drawn with.
    groups: Vec<[[std::cell::OnceCell<wgpu::BindGroup>; 3]; 3]>,
    /// For the textures that are drawn together.
    mixed: RefCell<HashMap<Maps, wgpu::BindGroup>>,
}

/// Textures and how they go on outside.
type Maps = Vec<(usize, [u8; 2])>;

impl Textures {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, icon: &Icon) -> Self {
        let views: Vec<_> = icon
            .textures()
            .iter()
            .map(|texture| upload(device, queue, texture))
            .collect();
        Textures {
            groups: views.iter().map(|_| Default::default()).collect(),
            views,
            mixed: RefCell::default(),
        }
    }
}

fn bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    maps: &[(&wgpu::TextureView, &wgpu::Sampler)],
) -> wgpu::BindGroup {
    let entries: Vec<_> = maps
        .iter()
        .flat_map(|(view, sampler)| {
            [
                wgpu::BindingResource::TextureView(view),
                wgpu::BindingResource::Sampler(sampler),
            ]
        })
        .enumerate()
        .map(|(n, resource)| wgpu::BindGroupEntry {
            binding: n as u32,
            resource,
        })
        .collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("tile pictures"),
        layout,
        entries: &entries,
    })
}

/// A texture with its smaller versions, for the tiles of a small window.
fn upload(device: &wgpu::Device, queue: &wgpu::Queue, texture: &Texture) -> wgpu::TextureView {
    let [width, height] = texture.size.map(|side| side as u32);
    let size = |level: u32| wgpu::Extent3d {
        width: (width >> level).max(1),
        height: (height >> level).max(1),
        depth_or_array_layers: 1,
    };
    let levels = width.max(height).ilog2() + 1;
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("tile pictures"),
        size: size(0),
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let mut pixels = std::borrow::Cow::Borrowed(&texture.pixels);
    for level in 0..levels {
        if level > 0 {
            let (from, to) = (size(level - 1), size(level));
            pixels = std::borrow::Cow::Owned(halved(&pixels, from, to));
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: level,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size(level).width * 4),
                rows_per_image: None,
            },
            size(level),
        );
    }
    target.create_view(&Default::default())
}

/// The means of two by two pixels.
fn halved(pixels: &[u8], from: wgpu::Extent3d, to: wgpu::Extent3d) -> Vec<u8> {
    let mut out = Vec::with_capacity((to.width * to.height * 4) as usize);
    for y in 0..to.height {
        for x in 0..to.width {
            for c in 0..4 {
                let at = |dx: u32, dy: u32| {
                    let x = (2 * x + dx).min(from.width - 1);
                    let y = (2 * y + dy).min(from.height - 1);
                    u32::from(pixels[((y * from.width + x) * 4 + c) as usize])
                };
                out.push(((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4) as u8);
            }
        }
    }
    out
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::menu::title::Title;
    use alchemii_disc::icon::Banner;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    /// The answer of a request that is ready at once, as the native backends' are.
    fn now<T>(answer: impl Future<Output = T>) -> T {
        match pin!(answer).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(answer) => answer,
            Poll::Pending => panic!("not a native backend"),
        }
    }

    fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter =
            now(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
        now(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
    }

    /// `quads` over a whole target of `size`, as RGBA rows.
    fn drawn(
        (device, queue): &(wgpu::Device, wgpu::Queue),
        gpu: &mut Gpu,
        textures: &Textures,
        (quads, pixels): (&[Quad], &[Texture]),
        [w, h]: [u32; 2],
        radius: f32,
    ) -> Vec<u8> {
        let size = [w as f32, h as f32];
        let slot = Slot {
            mark: MARK,
            key: 0,
            rect: [0., 0., size[0], size[1]],
            clip: [0., 0., size[0], size[1]],
            radius,
        };
        let mut list = List::new(size, true);
        let start = list.add(&slot, quads, pixels);
        gpu.fill(device, &list);
        queue.write_buffer(gpu.buffer.as_ref().unwrap(), 0, &list.bytes);
        if let Some((buffer, _)) = &gpu.mixes {
            queue.write_buffer(buffer, 0, &list.mixes);
        }
        let extent = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let view = target.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            gpu.draw(device, &mut pass, format, textures, start, quads);
        }
        queue.submit([encoder.finish()]);
        read(device, queue, &target, (w, h))
    }

    /// The rows of a target of four bytes a pixel.
    fn read(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &wgpu::Texture,
        (w, h): (u32, u32),
    ) -> Vec<u8> {
        let row = (w * 4).next_multiple_of(256);
        let read = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * h),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &read,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            target.size(),
        );
        queue.submit([encoder.finish()]);
        let slice = read.slice(..);
        slice.map_async(wgpu::MapMode::Read, |result| result.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let data = slice.get_mapped_range().unwrap();
        data.chunks(row as usize)
            .flat_map(|line| line[..w as usize * 4].to_vec())
            .collect()
    }

    #[test]
    fn pieces_are_tinted_repeated_added_and_kept_inside_round_corners() {
        let Some(on) = device() else {
            return;
        };
        let mut gpu = Gpu::new(&on.0, &on.1);
        // Black beside white.
        let textures = Textures {
            views: vec![upload(
                &on.0,
                &on.1,
                &Texture {
                    size: [2, 1],
                    pixels: vec![0, 0, 0, 255, 255, 255, 255, 255],
                },
            )],
            groups: vec![Default::default()],
            mixed: RefCell::default(),
        };
        let strip = |y: f32, h: f32, wrap: u8| Quad {
            place: [64., 0., 0., h, 0., y],
            texture: Some(0),
            wrap: [wrap, 0],
            // Twice the texture's width.
            uv: [[0., 0.], [2., 0.], [0., 1.], [2., 1.]],
            colors: [[1.; 4]; 4],
            black: [1., 0., 0., 1.],
            white: [0., 0., 1., 1.],
            adds: false,
            mix: None,
        };
        let light = Quad {
            place: [64., 0., 0., 16., 0., 0.],
            texture: None,
            uv: [[0.; 2]; 4],
            colors: [[0., 1., 0., 0.5]; 4],
            black: [0.; 4],
            white: [1.; 4],
            adds: true,
            ..strip(0., 0., 0)
        };
        let quads = [
            strip(0., 16., 0),
            strip(16., 16., 1),
            strip(32., 16., 2),
            light,
        ];
        let picture = drawn(&on, &mut gpu, &textures, (&quads, &[]), [64, 64], 8.);
        let at =
            |x: usize, y: usize| <[u8; 4]>::try_from(&picture[(y * 64 + x) * 4..][..4]).unwrap();
        // The texture blends a little even near the middle of its two texels.
        let is = |x: usize, y: usize, color: [u8; 3]| {
            let found = at(x, y);
            let close = found.iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 12);
            assert!(close, "{x}, {y}: {found:?}, not {color:?}");
        };
        let (red, blue) = ([255, 0, 0], [0, 0, 255]);
        // Clamped, with half the green on top.
        is(7, 3, [255, 128, 0]);
        is(40, 3, [0, 128, 255]);
        for (x, color) in [(7, red), (24, blue), (40, red), (56, blue)] {
            is(x, 20, color);
        }
        for (x, color) in [(7, red), (24, blue), (40, blue), (56, red)] {
            is(x, 40, color);
        }
        assert_eq!(at(32, 56), [255; 4], "white where nothing is");
        assert_eq!(at(0, 0), [0, 0, 0, 255], "outside the corner");
    }

    #[test]
    fn colour_stages_come_out_as_they_should() {
        use alchemii_disc::icon::blend::{Bend, Stages};
        let Some(on) = device() else {
            return;
        };
        let mut gpu = Gpu::new(&on.0, &on.1);
        // A plain sequence of numbers that look like chance.
        let mut seed = 1u32;
        let mut any = |below: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % below
        };
        let pixels: Vec<Texture> = (0..3)
            .map(|_| Texture {
                size: [8, 4],
                pixels: (0..8 * 4 * 4).map(|_| any(256) as u8).collect(),
            })
            .collect();
        let views: Vec<_> = pixels.iter().map(|one| upload(&on.0, &on.1, one)).collect();
        let textures = Textures {
            groups: views.iter().map(|_| Default::default()).collect(),
            views,
            mixed: RefCell::default(),
        };
        let mut quads = Vec::new();
        const SIDE: usize = 16;
        for n in 0..256 {
            let mut stages = Stages::default();
            stages.swaps = [0xe4, 0x1b, 0xc0, 0xff];
            stages.bends = vec![Bend {
                coord: 1,
                map: 2,
                scale: [0.5, 1.],
            }];
            stages.list = (0..1 + any(5))
                .map(|_| {
                    let mut stage: [u8; 16] = std::array::from_fn(|_| any(256) as u8);
                    stage[0] = any(2) as u8;
                    stage[1] = [4, 0xff][any(2) as usize];
                    stage[2] = [0, 1, 2, 0xff][any(4) as usize];
                    stage[3] = (any(16) as u8) << 1;
                    for at in [6, 10] {
                        stage[at] = (any(2) | any(3) << 4 | any(4) << 6) as u8;
                    }
                    for at in [8, 9] {
                        stage[at] &= 0x77;
                    }
                    stage[12] = 0;
                    stage[13] = (any(4) << 3 | any(8)) as u8;
                    stage
                })
                .collect();
            // The last gives the result, which half of them show whole.
            if let Some(last) = stages.list.last_mut() {
                last[7] &= !6;
                last[11] &= !6;
            }
            stages.solid = n % 2 == 0;
            let mut color = || std::array::from_fn(|_| any(256) as f32 / 255.);
            let mix = Mix {
                maps: vec![(0, [0, 1]), (1, [1, 2]), (2, [2, 0])],
                coords: vec![
                    [[0., 0.], [1., 0.], [0., 1.], [1., 1.]],
                    [[0.2, 1.5], [1.1, 1.5], [0.1, 0.3], [1.1, 0.3]],
                ],
                registers: [color(), color(), color()],
                constants: [color(), color(), color(), color()],
                matrices: [
                    [[0.01, 0., 0.004], [0., 0.01, 0.]],
                    [[0.02, -0.01, 0.], [0.01, 0.02, 0.]],
                    [[0., 0., -0.02], [0.005, 0., 0.01]],
                ],
                stages: Arc::new(stages),
            };
            quads.push(Quad {
                place: [SIDE as f32, 0., 0., SIDE as f32, 0., 0.],
                texture: None,
                wrap: [0; 2],
                uv: [[0., 0.], [1., 0.], [0., 1.], [1., 1.]],
                colors: [color(), color(), color(), color()],
                black: [0.; 4],
                white: [1.; 4],
                adds: false,
                mix: Some(mix),
            });
        }
        let mut varied = 0;
        for (n, quad) in quads.iter().enumerate() {
            let one = std::slice::from_ref(quad);
            let picture = drawn(
                &on,
                &mut gpu,
                &textures,
                (one, &pixels),
                [SIDE as u32; 2],
                0.,
            );
            varied += usize::from(picture.chunks(4).any(|pixel| pixel != &picture[..4]));
            for (at, found) in picture.chunks(4).enumerate() {
                let [u, v] = [at % SIDE, at / SIDE].map(|at| (at as f32 + 0.5) / SIDE as f32);
                let pane = std::array::from_fn(|c| {
                    let [a, b, e, d] = quad.colors.map(|color| color[c]);
                    (a + (b - a) * u) * (1. - v) + (e + (d - e) * u) * v
                });
                let [r, g, b, a] = quad.mix.as_ref().unwrap().shade(&pixels, [u, v], pane);
                for (found, value) in found.iter().zip([r, g, b]) {
                    // Over white.
                    let value = (value * a + 1. - a) * 255.;
                    let off = (f32::from(*found) - value).abs();
                    // A GPU places a texel's weights in steps, which stages multiply.
                    assert!(off < 12., "program {n}, {u} {v}: {found}, not {value}");
                }
            }
        }
        assert!(varied > 50, "only {varied} show anything");
    }

    /// `ALCHEMII_BANNERS=<folder of opening.bnr files> cargo test -p alchemii-gui-rune -- --ignored
    /// banners`: the GPU's picture is the one that `Icon::draw` makes, all through each loop.
    /// With `ALCHEMII_DESIGN=<folder>` too, writes 24 frames of each loop there.
    #[test]
    #[ignore = "needs the owner's own files"]
    fn banners_look_the_same_on_the_gpu() {
        let folder = std::env::var_os("ALCHEMII_BANNERS").expect("ALCHEMII_BANNERS");
        let on = device().expect("a GPU");
        let mut gpu = Gpu::new(&on.0, &on.1);
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|kind| kind != "bnr") {
                continue;
            }
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            let file = std::fs::read(&path).unwrap();
            for (kind, icon, size) in [
                (
                    "icon",
                    Icon::parse(&file, "ENG", &crate::lettering::Letters).unwrap(),
                    crate::cover::SIZE,
                ),
                (
                    "banner",
                    Banner::parse(&file, "ENG", &crate::lettering::Letters)
                        .unwrap()
                        .picture,
                    crate::menu::title::SIZE,
                ),
            ] {
                let name = format!("{name}-{kind}");
                let textures = Textures::new(&on.0, &on.1, &icon);
                let start = icon.still(size).unwrap().0;
                let [w, h] = size;
                let (mut worst, mut mean, mut pieces) = (0f32, 0f32, 0);
                for n in 0..24 {
                    // A banner from its very start, an icon from its still.
                    let first = if icon.intro() > 0 {
                        0.
                    } else {
                        f64::from(start)
                    };
                    let all = icon.intro() + icon.frames();
                    let at = icon.repeated(first + (n * all) as f64 / 24.);
                    let quads = icon.quads(at, [w as f32, h as f32]);
                    pieces = pieces.max(quads.len());
                    let picture = drawn(
                        &on,
                        &mut gpu,
                        &textures,
                        (&quads, icon.textures()),
                        [w as u32, h as u32],
                        0.,
                    );
                    let same = icon.draw(at, [w, h], 1);
                    let off = picture
                        .iter()
                        .zip(&same)
                        .filter(|(a, b)| a.abs_diff(**b) > 12);
                    worst = worst.max(off.count() as f32 / same.len() as f32);
                    let sum: u32 = picture
                        .iter()
                        .zip(&same)
                        .map(|(a, b)| u32::from(a.abs_diff(*b)))
                        .sum();
                    mean = mean.max(sum as f32 / same.len() as f32);
                    if let Some(folder) = crate::design::dir() {
                        let file = std::fs::File::create(folder.join(format!("{name}-{n:02}.png")));
                        let mut encoder = png::Encoder::new(file.unwrap(), w as u32, h as u32);
                        encoder.set_color(png::ColorType::Rgba);
                        encoder
                            .write_header()
                            .unwrap()
                            .write_image_data(&picture)
                            .unwrap();
                    }
                }
                let bytes: usize = icon.textures().iter().map(|one| one.pixels.len()).sum();
                eprintln!(
                    "{name}: {} frames, starts at {start}, up to {pieces} pieces, {} KB of textures; worst frame differs {mean:.2} of 255, {:.2}% by more than 12",
                    icon.frames(),
                    bytes / 1024,
                    worst * 100.
                );
                assert!(mean < 2. && worst < 0.02, "{name}");
            }
        }
    }

    /// The pictures, whether a game shows over the menu, and the games' own banners.
    struct Shelf(Vec<Arc<TilePicture>>, Arc<AtomicBool>, Vec<Option<Title>>);

    impl crate::menu::Menu for Shelf {
        fn tiles(&mut self) -> Vec<crate::menu::Tile> {
            let tile = |(n, picture): (usize, &Arc<TilePicture>)| crate::menu::Tile {
                key: n.to_string(),
                name: format!("Game {n}"),
                picture: Some(picture.clone()),
                ..Default::default()
            };
            self.0.iter().enumerate().map(tile).collect()
        }
        fn title(&mut self, key: &str) -> Option<std::sync::mpsc::Receiver<Title>> {
            let (send, receive) = std::sync::mpsc::channel();
            let n: usize = key.parse().unwrap();
            if let Some(title) = self.2.get_mut(n).and_then(Option::take) {
                send.send(title).unwrap();
            }
            Some(receive)
        }
        fn play(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn add(&mut self, _: Vec<std::path::PathBuf>) -> Result<(), String> {
            Ok(())
        }
        fn remove(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn extensions(&self) -> &'static [&'static str] {
            &[]
        }
        fn fresh_starts(&self) -> bool {
            true
        }
        fn rebuilds(&self) -> bool {
            true
        }
        fn records(&self) -> bool {
            std::env::var_os("ALCHEMII_DESIGN_RECORD").is_some()
        }
        fn folders(&self) -> Vec<String> {
            Vec::new()
        }
        fn settings(&mut self) -> Result<crate::settings::Data, String> {
            Err(String::new())
        }
        fn save_display(&mut self, _: &alchemii_gui::display::Edits) -> Result<(), String> {
            Ok(())
        }
        fn save_sound(&mut self, _: crate::settings::Sound) -> Result<(), String> {
            Ok(())
        }
        fn save_overlay(&mut self, _: &crate::overlay::Overlay) -> Result<(), String> {
            Ok(())
        }
        fn save_disc(&mut self, _: crate::settings::Disc) -> Result<(), String> {
            Ok(())
        }
        fn save_dsu(&mut self, _: &[crate::host::dsu::DsuServerConfig]) -> Result<(), String> {
            Ok(())
        }
        fn poll(&mut self) -> crate::menu::Poll {
            crate::menu::Poll {
                playing: self.1.load(Ordering::Relaxed),
                ..Default::default()
            }
        }
    }

    fn shelf(
        pictures: Vec<Arc<TilePicture>>,
        playing: Arc<AtomicBool>,
        titles: Vec<Option<Title>>,
        scale: f32,
    ) -> rune::Runtime<State> {
        let (app, _) = crate::menu::app(Box::new(Shelf(pictures, playing, titles)));
        let mut rt = app.headless_runtime((1280., 800.), rune::Env::new(false, scale));
        crate::design::settle(&mut rt);
        rt
    }

    /// For each slot in the frame, whether its picture runs.
    fn running(rt: &mut rune::Runtime<State>) -> Vec<bool> {
        rt.update(|_, _| ());
        crate::design::settle(rt);
        let slots = rt
            .instances()
            .iter()
            .filter(|one| one.params[1] == KIND_EFFECT);
        slots.map(|one| one.uv[0] > 0.).collect()
    }

    #[test]
    fn tiles_move_only_while_the_page_is_in_front() {
        let (w, h) = (crate::cover::SIZE[0], crate::cover::SIZE[1]);
        let picture = |icon| {
            Arc::new(TilePicture {
                still: vec![200; w * h * 4],
                icon,
            })
        };
        let playing = Arc::new(AtomicBool::new(false));
        let mut rt = shelf(
            vec![picture(Some((Icon::default(), 0.))), picture(None)],
            playing.clone(),
            Vec::new(),
            1.,
        );
        assert_eq!(running(&mut rt), [true], "a cover has no slot");
        playing.store(true, Ordering::Relaxed);
        assert_eq!(running(&mut rt), [false], "a game is over the menu");
        playing.store(false, Ordering::Relaxed);
        rt.state.hidden.store(true, Ordering::Relaxed);
        assert_eq!(running(&mut rt), [false], "the window is hidden");
        rt.state.hidden.store(false, Ordering::Relaxed);
        assert_eq!(running(&mut rt), [true]);
        crate::theme::save_reduced(true).unwrap();
        assert!(
            running(&mut rt).is_empty(),
            "reduced motion keeps the still"
        );
        crate::theme::save_reduced(false).unwrap();
        assert_eq!(running(&mut rt), [true]);
    }

    #[test]
    fn an_open_game_shows_and_plays_its_own_banner_until_it_closes() {
        let heard = crate::sound::record();
        let picture = |[w, h]: [usize; 2]| TilePicture {
            still: vec![200; w * h * 4],
            icon: Some((Icon::default(), 0.)),
        };
        let title = Title {
            picture: picture(crate::menu::title::SIZE),
            sound: Some(alchemii_disc::jingle::Sound {
                rate: 32_000,
                frames: vec![[0; 2]; 100],
                repeats: None,
            }),
        };
        let tile = Arc::new(picture(crate::cover::SIZE));
        let tiles = vec![tile.clone(), tile];
        let playing = Arc::new(AtomicBool::new(false));
        let mut rt = shelf(tiles, playing.clone(), vec![Some(title), None], 1.);
        let sounds = || {
            let asked = std::mem::take(&mut *heard.borrow_mut());
            let sound = |message| match message {
                crate::sound::Message::Ask(alchemii_ui_sound::Request::Title(title)) => {
                    Some(title.is_some())
                }
                _ => None,
            };
            asked.into_iter().filter_map(sound).collect::<Vec<_>>()
        };
        let marks = |rt: &rune::Runtime<State>| -> Vec<u32> {
            rt.instances()
                .iter()
                .filter(|one| one.params[1] == KIND_EFFECT)
                .map(|one| one.border[0] as u32 | (one.border[1] as u32) << 16)
                .collect()
        };
        rt.update(|s, _| s.open_game(0));
        assert_eq!(running(&mut rt), [true]);
        assert_eq!(marks(&rt), [BANNER]);
        assert_eq!(sounds(), [true], "once");
        let held = Arc::downgrade(rt.state.open.as_ref().unwrap().picture().unwrap());
        playing.store(true, Ordering::Relaxed);
        assert_eq!(running(&mut rt), [false], "a game is over the menu");
        playing.store(false, Ordering::Relaxed);
        crate::theme::save_reduced(true).unwrap();
        assert!(running(&mut rt).is_empty(), "reduced motion keeps a still");
        crate::theme::save_reduced(false).unwrap();
        rt.update(|s, _| s.show(crate::menu::Screen::Home));
        assert_eq!(running(&mut rt), [true, true]);
        assert_eq!(sounds(), [false]);
        assert!(held.upgrade().is_none(), "it is freed with its page");
        // One without a banner keeps its tile.
        rt.update(|s, _| s.open_game(1));
        assert_eq!(running(&mut rt), [true]);
        assert_eq!(marks(&rt), [MARK + 1]);
        assert!(sounds().is_empty());
    }

    /// With the same variables as above, the time this thread takes for a full page at 1280 by
    /// 800 points and twice the pixels, and four pictures of it. Run it with `--release`.
    #[cfg(unix)]
    #[test]
    #[ignore = "needs the owner's own files"]
    fn banners_fill_a_page() {
        let folder = std::env::var_os("ALCHEMII_BANNERS").expect("ALCHEMII_BANNERS");
        let mut files: Vec<_> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|kind| kind == "bnr"))
            .collect();
        files.sort();
        let titles = files
            .iter()
            .map(|path| {
                let banner = Banner::parse(
                    &std::fs::read(path).unwrap(),
                    "ENG",
                    &crate::lettering::Letters,
                )?;
                let (_, still) = banner.picture.still(crate::menu::title::SIZE)?;
                Some(Title {
                    picture: TilePicture {
                        still,
                        icon: Some((banner.picture, 0.)),
                    },
                    sound: banner.sound,
                })
            })
            .collect();
        let pictures: Vec<_> = files
            .iter()
            .map(|path| {
                let icon = Icon::parse(
                    &std::fs::read(path).unwrap(),
                    "ENG",
                    &crate::lettering::Letters,
                )
                .unwrap();
                let (start, still) = icon.still(crate::cover::SIZE).unwrap();
                Arc::new(TilePicture {
                    still,
                    icon: Some((icon, start)),
                })
            })
            .collect();
        let all = pictures.iter().cycle().take(11).cloned().collect();
        let (app, _) = crate::menu::app(Box::new(Shelf(all, Default::default(), titles)));
        let config = rune::tooling::headless::HeadlessStepperConfig::default()
            .size(1280., 800.)
            .scale(2.)
            .dark(false)
            .run_on_ready(true);
        let mut menu = app.headless_stepper(config).unwrap();
        let spent = || {
            let mut time = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: `time` outlives the call.
            unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
            time.tv_sec as f64 * 1e3 + time.tv_nsec as f64 / 1e6
        };
        let median = |mut times: Vec<f64>| {
            times.sort_by(f64::total_cmp);
            times.get(times.len() / 2).copied().unwrap_or(f64::NAN)
        };
        let save = |menu: &mut rune::tooling::headless::HeadlessStepper<State>, name: &str| {
            if let Some(folder) = crate::design::dir() {
                let picture = menu.read_rgba_buffer().unwrap();
                let file = std::fs::File::create(folder.join(name)).unwrap();
                let mut encoder = png::Encoder::new(file, picture.width, picture.height);
                encoder.set_color(png::ColorType::Rgba);
                let mut writer = encoder.write_header().unwrap();
                writer.write_image_data(&picture.bytes).unwrap();
            }
        };
        menu.step_frames(60).unwrap();
        for n in 0..4 {
            save(&mut menu, &format!("page-{n}.png"));
            menu.step_frames(90).unwrap();
        }
        let frames = |menu: &mut rune::tooling::headless::HeadlessStepper<State>, count: usize| {
            let (mut cpu, mut gpu) = (Vec::new(), Vec::new());
            for _ in 0..count {
                let before = spent();
                let times = menu.step_frame().unwrap();
                cpu.push(spent() - before);
                gpu.extend(times.gpu_ms);
            }
            (median(cpu), median(gpu))
        };
        let (moving, moving_gpu) = frames(&mut menu, 600);
        for n in 0..files.len() {
            menu.update(move |s, _| s.open_game(n));
            for (step, count) in [8, 40, 150, 300].into_iter().enumerate() {
                menu.step_frames(count).unwrap();
                save(&mut menu, &format!("title-{n}-{step}.png"));
            }
            let (cpu, gpu) = frames(&mut menu, 120);
            eprintln!("banner {n}: a frame takes {cpu:.3} ms, on the GPU {gpu:.3} ms");
            menu.update(|s, _| s.show(crate::menu::Screen::Home));
            menu.step_frames(30).unwrap();
        }
        crate::theme::save_reduced(true).unwrap();
        menu.update(|_, _| ());
        menu.step_frames(60).unwrap();
        save(&mut menu, "page-still.png");
        let (still, still_gpu) = frames(&mut menu, 600);
        crate::theme::save_reduced(false).unwrap();
        eprintln!(
            "one frame takes {moving:.3} ms with moving tiles and {still:.3} ms with still ones, and the GPU {moving_gpu:.3} and {still_gpu:.3} ms; at 60 frames a second the moving page takes {:.1}% of a core",
            moving * 6.
        );
    }
}
