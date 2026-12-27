use super::*;
use alchemii_gpu::WidescreenHud;
use alchemii_render::{WindowAspect, WindowField};

const WIDE_SOURCE: Rect = Rect {
    x: 12,
    y: 3,
    width: 48,
    height: 36,
};

fn project(view_width: f32, p0: f32, scissor: [u32; 2], cull: u32) -> State {
    scene_state_with_xf(
        72,
        44,
        &[
            (0x00, cull << 14),
            (0x28, 0),
            (0xc0, 0x8_fff0),
            (0xc1, 0x8_ff80),
            (0x20, scissor[0] << 12),
            (0x21, scissor[1] << 12 | 43),
        ],
        &[
            (0x101a, (view_width / 2.).to_bits()),
            (0x101b, 18_f32.to_bits()),
            (0x101d, 36_f32.to_bits()),
            (0x101e, 21_f32.to_bits()),
            (0x1020, p0.to_bits()),
            (0x1021, 0),
            (0x1022, (4_f32 / 3.).to_bits()),
            (0x1023, 0),
            (0x1024, 0),
            (0x1025, (-0.5_f32).to_bits()),
            (0x1026, 0),
        ],
        1 << 9,
    )
}

fn marker(gpu: &mut Renderer, state: &State, x: f32, y: f32, reverse: bool, rgb: [i32; 3]) {
    let mut triangle = [
        [x - 0.08, y - 0.13, -1.],
        [x + 0.08, y - 0.13, -1.],
        [x, y + 0.13, -1.],
    ];
    if reverse {
        triangle.swap(0, 1);
    }
    gpu.draw(&colour_draw(state.clone(), triangle, rgb));
}

fn display_copy(gpu: &mut Renderer, source: Rect, generation: u64, copy_state: State) -> Range {
    let stride = source.width * 2;
    let range = Range {
        address: 0x10000,
        bytes: (stride * source.height) as usize,
        generation,
    };
    gpu.push(Command::Copy(Box::new(Copy {
        pending_ram: false,
        state: copy_state,
        rect: source,
        control: 1 << 14,
        destination: range.address,
        stride,
        range: Some(range),
    })));
    range
}

fn scanout(
    gpu: &mut Renderer,
    source: Rect,
    mut range: Range,
    step: u32,
    first: u32,
    field: impl Into<WindowField>,
) -> Picture {
    let stride = source.width * 2;
    range.address += stride * first;
    range.bytes -= (stride * first) as usize;
    gpu.push_for_window(
        Command::Present(Present {
            frame: Frame {
                number: u64::from(first),
                time: 100 + u64::from(first),
                field_cycles: 17,
                width: source.width as usize,
                height: (source.height / step) as usize,
                even: first == 1,
                interlaced: step == 2,
                rgb: [42, 50, 60].repeat((source.width * source.height / step) as usize),
            },
            range: Some(range),
            stride: stride * step,
            yuyv: None,
            bands: Vec::new(),
        }),
        field.into(),
    )
    .unwrap()
}

fn bounds(pixels: &[[u8; 3]], width: u32, colour: [u8; 3]) -> Option<[u32; 4]> {
    pixels
        .iter()
        .enumerate()
        .filter(|(_, pixel)| **pixel == colour)
        .map(|(i, _)| (i as u32 % width, i as u32 / width))
        .fold(None, |bounds, (x, y)| {
            let [l, r, t, b] = bounds.unwrap_or([x, x, y, y]);
            Some([l.min(x), r.max(x), t.min(y), b.max(y)])
        })
}

#[test]
fn widened_frustum_preserves_spacing_scissors_culling_and_field_lines() {
    let Some(gfx) = adapter() else {
        return;
    };
    let source = WIDE_SOURCE;
    let colours = [[210, 14, 0], [0, 220, 13], [15, 0, 230], [155, 99, 2]];
    for scale in [1, 2] {
        let run = |wide| {
            let mut gpu = Renderer::new(
                gfx.clone(),
                Options {
                    scale,
                    efb_readbacks: false,
                },
            )
            .unwrap();
            if wide {
                wait(
                    gpu.configure_widescreen(WidescreenHud::Center, PresentationOptions::default()),
                )
                .unwrap();
            }
            clear(&mut gpu, source, [0; 3], Some(0));
            let full = project(48., 1., [0, 71], 1);
            for (x, colour) in [(-1.16, colours[0]), (0., colours[1]), (1.16, colours[2])] {
                marker(&mut gpu, &full, x, 0., false, colour);
                marker(&mut gpu, &full, x, 0.45, true, [233, 0, 233]);
            }
            // This XF load changes p0 independently of the other five coefficients.
            let shifted = project(48., 1.04, [0, 71], 1);
            marker(&mut gpu, &shifted, -1.10, -0.45, false, colours[3]);
            let partial = project(48., 1., [12, 43], 1);
            marker(&mut gpu, &partial, 1.16, 0.65, false, [9, 8, 7]);
            marker(&mut gpu, &partial, 0., 0.65, false, [8, 9, 7]);
            let range = display_copy(&mut gpu, source, 1, full);
            let picture = scanout(&mut gpu, source, range, 1, 0, WindowAspect::Standard);
            assert_eq!(picture.is_widened(), wide);
            let [width, height] = picture.window_size();
            assert_eq!(
                [width, height],
                [if wide { 64 } else { 48 } * scale, 36 * scale]
            );
            let pixels = window_rgb(&mut gpu, &picture);
            let capture = gpu.capture(picture).unwrap();
            for first in 0..=1 {
                let field = scanout(&mut gpu, source, range, 2, first, WindowAspect::Standard);
                assert_eq!(field.window_size(), [width, height / 2]);
                let rows = window_rgb(&mut gpu, &field);
                for (i, row) in rows.chunks_exact(width as usize).enumerate() {
                    let i = i as u32;
                    let from =
                        ((i / scale * 2 + first) * scale + i % scale) as usize * width as usize;
                    assert_eq!(row, &pixels[from..from + width as usize]);
                }
            }
            if wide {
                // CPU writes to inactive lines can change the generation of
                // the span while the active lines still match the same copy.
                let field = scanout(
                    &mut gpu,
                    source,
                    Range {
                        generation: 2,
                        ..range
                    },
                    2,
                    0,
                    WindowField {
                        aspect: WindowAspect::Standard,
                        copy: Some(range),
                    },
                );
                assert!(field.is_widened());
                assert_eq!(field.window_size(), [width, height / 2]);
                assert_eq!(
                    gpu.capture(field).unwrap().rgb,
                    [42, 50, 60].repeat(48 * 18)
                );
            }
            if wide {
                assert_eq!(gpu.widescreen_statistics().unwrap().widened, 1);
            }
            (width, pixels, capture.rgb)
        };
        let (normal_width, normal, normal_rgb) = run(false);
        let (wide_width, wide, wide_rgb) = run(true);
        assert_eq!(normal_rgb, wide_rgb);
        for colour in [colours[0], colours[2], colours[3]] {
            let colour = colour.map(|c| c as u8);
            assert!(bounds(&normal, normal_width, colour).is_none());
            assert!(bounds(&wide, wide_width, colour).is_some());
        }
        let expected = bounds(&normal, normal_width, colours[1].map(|c| c as u8)).unwrap();
        let shift = 8 * scale;
        assert_eq!(
            bounds(&wide, wide_width, colours[1].map(|c| c as u8)),
            Some([
                expected[0] + shift,
                expected[1] + shift,
                expected[2],
                expected[3]
            ])
        );
        for colour in [[233, 0, 233], [9, 8, 7]] {
            assert!(bounds(&wide, wide_width, colour).is_none());
        }
        assert!(bounds(&wide, wide_width, [8, 9, 7]).is_some());
    }
}

#[test]
fn orthographic_hud_maps_circle_and_source_edges() {
    let Some(gfx) = adapter() else {
        return;
    };
    let source = WIDE_SOURCE;
    let state = scene_state(72, 44, &[(0x28, 0), (0xc0, 0x8_fff0), (0xc1, 0x8_ff80)]);
    for scale in [1, 2] {
        for hud in [WidescreenHud::Center, WidescreenHud::Stretch] {
            let mut gpu = Renderer::new(
                gfx.clone(),
                Options {
                    scale,
                    efb_readbacks: false,
                },
            )
            .unwrap();
            wait(gpu.configure_widescreen(hud, PresentationOptions::default())).unwrap();
            clear(&mut gpu, source, [0; 3], Some(0));
            let mut circle = colour_draw(state.clone(), [[0.; 3]; 3], [24, 203, 35]);
            circle.primitive = Primitive::TriangleFan;
            circle.vertices = std::iter::once([36., 21., -0.5])
                .chain((0..=32).map(|i| {
                    let angle = f32::from(i as u8) * std::f32::consts::TAU / 32.;
                    [36. + angle.cos() * 9., 21. + angle.sin() * 9., -0.5]
                }))
                .map(|position| Vertex {
                    position,
                    ..Default::default()
                })
                .collect();
            gpu.draw(&circle);
            for x in [12., 58.] {
                let mut line = colour_draw(state.clone(), [[0.; 3]; 3], [41, 23, 211]);
                line.vertices = quad(x, 10., 2., 4.);
                line.primitive = Primitive::Quads;
                gpu.draw(&line);
            }
            let range = display_copy(&mut gpu, source, 1, state.clone());
            let pic = scanout(&mut gpu, source, range, 1, 0, WindowAspect::Unknown);
            assert!(pic.is_widened());
            let [width, _] = pic.window_size();
            let pixels = window_rgb(&mut gpu, &pic);
            let [left, right, top, bottom] = bounds(&pixels, width, [24, 203, 35]).unwrap();
            let [a, b, _, _] = bounds(&pixels, width, [41, 23, 211]).unwrap();
            if hud == WidescreenHud::Center {
                assert_eq!(right - left, bottom - top);
                assert_eq!([a, b], [8 * scale, 56 * scale - 1]);
            } else {
                assert_eq!(right - left + 1, 24 * scale);
                assert_eq!([a, b], [0, 64 * scale - 1]);
            }
            let guest_wide = scanout(&mut gpu, source, range, 1, 0, WindowAspect::Anamorphic);
            assert!(!guest_wide.is_widened());
            assert_eq!(guest_wide.window_size(), [48 * scale, 36 * scale]);
        }
    }
}

#[test]
fn copy_and_clear_boundaries_reject_the_entire_picture() {
    let Some(gfx) = adapter() else {
        return;
    };
    let source = WIDE_SOURCE;
    let full = project(48., 1., [0, 71], 0);
    let split = project(24., 1., [0, 71], 0);
    let mut gpu = Renderer::new(
        gfx.clone(),
        Options {
            scale: 1,
            efb_readbacks: false,
        },
    )
    .unwrap();
    wait(gpu.configure_widescreen(WidescreenHud::Center, PresentationOptions::default())).unwrap();

    let tile = Rect {
        x: 64,
        y: 19,
        width: 4,
        height: 4,
    };
    let texture_range = Range {
        address: 0x2000,
        generation: 1,
        bytes: 64,
    };
    let copy_texture = |gpu: &mut Renderer, tile, range: Range| {
        gpu.push(Command::Copy(Box::new(Copy {
            pending_ram: false,
            state: full.clone(),
            rect: tile,
            control: 6 << 4,
            stride: 64,
            destination: range.address,
            range: Some(range),
        })));
    };
    // Draw a perspective checker with one 2x2 square in each quadrant of
    // the copy. Derive the input coordinates from the viewport in project().
    clear(&mut gpu, source, [0; 3], Some(0));
    let checker = [[250, 20, 30], [20, 180, 75], [20, 180, 75], [250, 20, 30]];
    let checker_view = project(72., 1., [0, 71], 0);
    for (i, rgb) in checker.into_iter().enumerate() {
        let x = tile.x as f32 + (i % 2) as f32 * 2.;
        let y = tile.y as f32 + (i / 2) as f32 * 2.;
        let mut square = colour_draw(checker_view.clone(), [[0.; 3]; 3], rgb.map(i32::from));
        square.primitive = Primitive::Quads;
        square.vertices = quad(x, y, 2., 2.);
        for v in &mut square.vertices {
            let [x, y, _] = v.position;
            v.position = [(x - 36.) / 36., (y - 21.) / 24., -1.];
        }
        gpu.draw(&square);
    }
    copy_texture(&mut gpu, tile, texture_range);
    let copied = gpu.read_copy_wait(texture_range).unwrap();
    assert_eq!(copied.size, [4, 4]);
    for (i, pixel) in copied.rgba.as_chunks::<4>().0.iter().enumerate() {
        let [r, g, b] = checker[(i / 8) * 2 + (i % 4) / 2];
        assert_eq!(*pixel, [r, g, b, 255]);
    }
    // A clear covering the source can follow the offscreen pass and admit new 3D draws.
    let display = |gpu: &mut Renderer, generation, expect, evidence| {
        let range = display_copy(gpu, source, generation, full.clone());
        let picture = scanout(gpu, source, range, 1, 0, evidence);
        assert_eq!(picture.is_widened(), expect);
        range
    };
    clear(&mut gpu, source, [0; 3], Some(0));
    marker(&mut gpu, &full, 1.16, 0., false, [0, 210, 70]);
    let mut textured = colour_draw(
        scene_state(72, 44, &[(0x30, 3), (0x31, 3)]),
        [[0.; 3]; 3],
        [0; 3],
    );
    textured.primitive = Primitive::Quads;
    textured.vertices = quad(28., 10., 4., 4.);
    textured.images[0] = Some(Arc::new(Image {
        id: 1,
        size: [4, 4],
        format: 6,
        source: Some(texture_range),
        levels: vec![vec![0; 64]].into(),
        palette: None,
        key_mip: None,
        key_unavailable: false,
        retained_mips: None,
    }));
    textured.copy_dependencies.push(texture_range.generation);
    gpu.draw(&textured);
    let range = display(&mut gpu, 2, true, WindowAspect::Standard);
    let pic = scanout(&mut gpu, source, range, 1, 0, WindowAspect::Standard);
    let wide = window_rgb(&mut gpu, &pic);
    for y in 0..4 {
        for x in 0..4 {
            assert_eq!(wide[(7 + y) * 64 + (24 + x)], checker[y / 2 * 2 + x / 2]);
        }
    }
    display(&mut gpu, 3, true, WindowAspect::Standard); // An XFB copy does not clear.
    display(&mut gpu, 4, false, WindowAspect::Unknown);
    // The preceding orthographic draw scatters across this part of the live view.
    let tile = Rect { x: 34, ..tile };
    copy_texture(
        &mut gpu,
        tile,
        Range {
            generation: 11,
            ..texture_range
        },
    );
    clear(&mut gpu, tile, [0; 3], Some(0));
    display(&mut gpu, 5, false, WindowAspect::Standard);
    clear(&mut gpu, source, [0; 3], Some(0));
    marker(&mut gpu, &split, 0., 0., false, [0, 210, 70]);
    let range = display(&mut gpu, 6, false, WindowAspect::Standard);
    let changed = scanout(
        &mut gpu,
        source,
        Range {
            generation: 7,
            ..range
        },
        1,
        0,
        WindowAspect::Standard,
    );
    assert!(!changed.is_widened());
    assert_eq!(
        gpu.capture(changed).unwrap().rgb,
        [42, 50, 60].repeat(48 * 36)
    );
    clear(&mut gpu, source, [0; 3], Some(0));
    gpu.push(Command::Write {
        state: Box::new(full.clone()),
        pe: [15 | 16, 24, 0, 0, 2],
        address: (source.y << 12) | (source.x << 2),
        value: 0xff123456,
    });
    display(&mut gpu, 8, false, WindowAspect::Standard);
    clear(&mut gpu, source, [0; 3], Some(0));
    let filtered = scene_state(72, 44, &[(0x53, 32 | 32 << 12)]);
    let range = display_copy(&mut gpu, source, 9, filtered.clone());
    assert!(!scanout(&mut gpu, source, range, 1, 0, WindowAspect::Standard).is_widened());
    clear(
        &mut gpu,
        Rect {
            y: 2,
            height: 37,
            ..source
        },
        [0; 3],
        Some(0),
    );
    let range = display_copy(&mut gpu, source, 10, filtered);
    assert!(scanout(&mut gpu, source, range, 1, 0, WindowAspect::Unknown).is_widened());
    let stats = gpu.widescreen_statistics().unwrap();
    assert_eq!(stats.widened, 3);
    assert_eq!(stats.ineligible["CPU EFB poke"], 1);
    assert_eq!(stats.ineligible["ambiguous perspective aspect"], 1);
    assert_eq!(
        stats.ineligible["overlap with the live display footprint"],
        1
    );
    assert_eq!(stats.ineligible["partial perspective viewport"], 2);
    assert_eq!(stats.fields_without_live_copy, 1);
}

const MAIN: Rect = Rect {
    x: 0,
    y: 0,
    width: 384,
    height: 288,
};
const MASK: Rect = Rect {
    x: 0,
    y: 0,
    width: 64,
    height: 64,
};
const SILHOUETTE: Rect = Rect {
    width: 256,
    height: 256,
    ..MASK
};

fn box_draw(state: State, rect: Rect, colour: [i32; 3]) -> Draw {
    let mut draw = colour_draw(state, [[0.; 3]; 3], colour);
    draw.primitive = Primitive::Quads;
    draw.vertices = quad(
        rect.x as f32,
        rect.y as f32,
        rect.width as f32,
        rect.height as f32,
    );
    draw
}

fn pass_state(view: Rect, scissor: Rect, jitter: f32, mask: u32, depth: u32) -> State {
    scene_state_with_xf(
        view.width,
        view.height,
        &[
            (0x28, 0),
            (0xc0, 0x8_fff0),
            (0xc1, 0x8_ff80),
            (0x20, (scissor.x << 12) | scissor.y),
            (
                0x21,
                ((scissor.x + scissor.width - 1) << 12) | (scissor.y + scissor.height - 1),
            ),
            (0x43, 1 | 64),
            (0x40, depth),
            (0x41, mask),
        ],
        &[(0x101e, (view.height as f32 / 2. + jitter).to_bits())],
        1 << 9,
    )
}

fn main_state(textured: bool, depth: u32) -> State {
    let mut bp = vec![(0x43, 1), (0x40, depth)];
    if textured {
        // 64×64 or 256×256 projective texture coordinates are set by the draw.
        bp.push((0x80, 0));
    } else {
        bp.extend([(0x28, 0), (0xc0, 0x8_fff0), (0xc1, 0x8_ff80)]);
    }
    scene_state_with_xf(
        MAIN.width,
        MAIN.height,
        &bp,
        &[
            (0x1020, 1_f32.to_bits()),
            (0x1021, 0),
            (0x1022, (4_f32 / 3.).to_bits()),
            (0x1023, 0),
            (0x1024, 0),
            (0x1025, (-0.5_f32).to_bits()),
            (0x1026, 0),
        ],
        1 << 9,
    )
}

fn copy_tile(
    gpu: &mut Renderer,
    rect: Rect,
    format: u32,
    generation: u64,
    cleanup: Option<Clear>,
) -> Range {
    let fmt = alchemii_texture::Format::from_code(format).unwrap();
    let (tw, th, tile_bytes) = fmt.tile();
    let stride = rect.width.div_ceil(tw) * tile_bytes;
    let range = Range {
        address: 0x200_000 + generation as u32 * 0x100_000,
        bytes: (stride * rect.height.div_ceil(th)) as usize,
        generation,
    };
    gpu.push(Command::Copy(Box::new(Copy {
        pending_ram: false,
        state: scene_state(MAIN.width, MAIN.height, &[(0x43, 1)]),
        rect,
        control: format << 4 | (u32::from(cleanup.is_some()) << 11) | 3,
        stride,
        destination: range.address,
        range: Some(range),
    })));
    if let Some(clear) = cleanup {
        gpu.push(Command::Clear(clear));
    }
    range
}

fn v2_clear(rect: Rect, rgb: [u8; 3], full: bool) -> Clear {
    Clear {
        rect,
        colour: [rgb[0], rgb[1], rgb[2], 255],
        colour_mask: true,
        alpha_mask: full,
        depth: full.then_some(0xff_ffff),
        format: 1,
    }
}

fn project_box(draw: &mut Draw) {
    for vertex in &mut draw.vertices {
        let [x, y, _] = vertex.position;
        vertex.position = [
            (2. * x / MAIN.width as f32) - 1.,
            ((2. * y / MAIN.height as f32) - 1.) * 0.75,
            -1.,
        ];
    }
}

fn sample_tile(gpu: &mut Renderer, range: Range, texture: Rect, format: u32, at: Rect) {
    let width = texture.width - 1;
    let height = texture.height - 1;
    let sampler = scene_state_with_xf(
        MAIN.width,
        MAIN.height,
        &[(0x43, 1), (0x30, width), (0x31, height)],
        &[
            (0x1020, 1_f32.to_bits()),
            (0x1021, 0),
            (0x1022, (4_f32 / 3.).to_bits()),
            (0x1023, 0),
            (0x1024, 0),
            (0x1025, (-0.5_f32).to_bits()),
            (0x1026, 0),
        ],
        1 << 9,
    );
    let mut draw = box_draw(sampler, at, [0; 3]);
    project_box(&mut draw);
    bind_copy(&mut draw, range, texture, format);
    gpu.draw(&draw);
}

fn bind_copy(draw: &mut Draw, range: Range, texture: Rect, format: u32) {
    draw.copy_dependencies.push(range.generation);
    draw.images[0] = Some(Arc::new(Image {
        id: range.generation,
        size: [texture.width, texture.height],
        format,
        source: Some(range),
        levels: vec![vec![0; range.bytes]].into(),
        palette: None,
        key_mip: None,
        key_unavailable: false,
        retained_mips: None,
    }));
}

#[derive(Clone, Copy, Debug)]
enum PassCase {
    Shadow,
    JitteredViewport,
    LargeViewport,
    Two,
    BackgroundBeforePass,
    GeometryCleanup,
    RgbCleanup,
    MissingDepthCleanup,
    ScissorTooWide,
    OverlapBetweenDraws,
    OverlapTrailing,
    OverlapTrailingLargeViewport,
}

impl PassCase {
    fn reason(self) -> Option<&'static str> {
        match self {
            Self::BackgroundBeforePass | Self::ScissorTooWide => {
                Some("offscreen pass outside its region")
            }
            Self::GeometryCleanup | Self::MissingDepthCleanup => {
                Some("incomplete offscreen cleanup")
            }
            Self::OverlapBetweenDraws
            | Self::OverlapTrailing
            | Self::OverlapTrailingLargeViewport => Some("overlap with the live display footprint"),
            _ => None,
        }
    }
}

#[test]
fn v2_independent_passes_and_live_overlap() {
    let Some(gfx) = adapter() else {
        return;
    };
    use PassCase::*;
    let run = |gpu: &mut Renderer, case| {
        let full = main_state(false, 0);
        let cleanup = v2_clear(MASK, [0, 255, 0], true);
        let mut initial = v2_clear(MAIN, [0, 0, 255], true);
        if !matches!(case, RgbCleanup | MissingDepthCleanup) {
            initial.depth = Some(0x3f_ffff);
        }
        gpu.push(Command::Clear(initial));
        if matches!(
            case,
            OverlapBetweenDraws | OverlapTrailing | OverlapTrailingLargeViewport
        ) {
            marker(gpu, &full, -0.85, -0.85, false, [255, 0, 255]);
        } else if matches!(case, BackgroundBeforePass) {
            let background = pass_state(MAIN, MAIN, 0., 24, 0);
            gpu.draw(&box_draw(background, MAIN, [0, 0, 255]));
        }
        let mut silhouette = None;
        if matches!(case, Two | BackgroundBeforePass | GeometryCleanup) {
            gpu.draw(&box_draw(
                pass_state(SILHOUETTE, SILHOUETTE, 0., 24, 31),
                SILHOUETTE,
                [255; 3],
            ));
            silhouette = Some(copy_tile(
                gpu,
                SILHOUETTE,
                0,
                1,
                (!matches!(case, GeometryCleanup)).then_some(v2_clear(SILHOUETTE, [0; 3], true)),
            ));
        }

        let mut ranges = Vec::new();
        if let Some(range) = silhouette {
            ranges.push(range);
        }
        if matches!(case, GeometryCleanup) {
            gpu.draw(&box_draw(
                pass_state(SILHOUETTE, SILHOUETTE, 0., 24, 31),
                SILHOUETTE,
                [0; 3],
            ));
        } else {
            let view = if matches!(case, LargeViewport | OverlapTrailingLargeViewport) {
                MAIN
            } else {
                MASK
            };
            let scissor = if matches!(case, ScissorTooWide) {
                Rect { width: 65, ..MASK }
            } else {
                MASK
            };
            let rgb = matches!(case, RgbCleanup | MissingDepthCleanup);
            let (mask, z) = if rgb {
                (
                    8,
                    if matches!(case, MissingDepthCleanup) {
                        31
                    } else {
                        0
                    },
                )
            } else {
                (24, 31)
            };
            let jitter = if matches!(case, JitteredViewport) {
                -0.5
            } else {
                0.
            };
            let stage = pass_state(view, scissor, jitter, mask, z);
            gpu.draw(&box_draw(stage.clone(), view, [255, 0, 0]));
            let right = Rect {
                x: 32,
                width: view.width - 32,
                ..view
            };
            gpu.draw(&box_draw(stage, right, [0, 0, 255]));
            let format = if silhouette.is_some() { 5 } else { 6 };
            let range = copy_tile(
                gpu,
                MASK,
                format,
                2,
                Some(if rgb {
                    v2_clear(MASK, [0, 255, 0], false)
                } else {
                    cleanup
                }),
            );
            ranges.push(range);
            if !matches!(case, OverlapTrailing | OverlapTrailingLargeViewport) {
                sample_tile(
                    gpu,
                    range,
                    MASK,
                    format,
                    Rect {
                        x: 160,
                        y: 20,
                        ..MASK
                    },
                );
            }
        }
        if !matches!(case, OverlapTrailing | OverlapTrailingLargeViewport) {
            marker(gpu, &full, 1.16, 0., false, [255, 0, 255]);
        }
        if let Some(range) = silhouette {
            sample_tile(
                gpu,
                range,
                SILHOUETTE,
                0,
                Rect {
                    x: 256,
                    y: 80,
                    ..MASK
                },
            );
        }
        if case.reason().is_none() {
            // Perspective moves this test into x=68..76, inside the stretched
            // mask clear. The shadow cases start with near depth there.
            let mut test = box_draw(
                main_state(false, 3),
                Rect {
                    x: 4,
                    y: 40,
                    width: 8,
                    height: 8,
                },
                [255, 255, 0],
            );
            project_box(&mut test);
            gpu.draw(&test);
        }
        let copies = ranges
            .iter()
            .map(|&range| {
                let copy = gpu.read_copy_wait(range).unwrap();
                (copy.size, copy.rgba)
            })
            .collect::<Vec<_>>();
        let peek = gpu
            .read_efb_wait()
            .unwrap()
            .read(&full, &[31, 24, 0, 1, 2], 4 * 8 + (8 << 12));
        let range = display_copy(gpu, MAIN, 3, full);
        let picture = scanout(gpu, MAIN, range, 1, 0, WindowAspect::Standard);
        let standard = gpu.capture(picture.clone()).unwrap().rgb;
        let repeat = scanout(gpu, MAIN, range, 1, 0, WindowAspect::Standard);
        assert_eq!(picture.is_widened(), repeat.is_widened());
        (picture, standard, peek, copies)
    };

    for (scale, hud, cases) in [
        (
            1,
            WidescreenHud::Center,
            &[
                Shadow,
                JitteredViewport,
                LargeViewport,
                Two,
                BackgroundBeforePass,
                GeometryCleanup,
                RgbCleanup,
                MissingDepthCleanup,
                ScissorTooWide,
                OverlapBetweenDraws,
                OverlapTrailing,
                OverlapTrailingLargeViewport,
            ][..],
        ),
        (
            2,
            WidescreenHud::Stretch,
            &[Shadow, JitteredViewport, LargeViewport, RgbCleanup][..],
        ),
    ] {
        let options = Options {
            scale,
            efb_readbacks: false,
        };
        for &case in cases {
            let mut ordinary = Renderer::new(gfx.clone(), options).unwrap();
            let mut wide = Renderer::new(gfx.clone(), options).unwrap();
            wait(wide.configure_widescreen(hud, PresentationOptions::default())).unwrap();
            let (_, standard, peek, copies) = run(&mut ordinary, case);
            let (picture, wide_standard, wide_peek, wide_copies) = run(&mut wide, case);
            assert_eq!(wide_standard, standard, "{case:?}");
            assert_eq!(wide_peek, peek, "{case:?}");
            assert_eq!(wide_copies, copies, "{case:?}");
            let stats = wide.widescreen_statistics().unwrap();
            if let Some(reason) = case.reason() {
                assert!(!picture.is_widened(), "{case:?}");
                assert_eq!(stats.ineligible, [(reason, 1)].into(), "{case:?}");
                continue;
            }
            assert!(picture.is_widened(), "{case:?}");
            assert_eq!(stats.widened, 1);
            let [width, _] = picture.window_size();
            assert_eq!(width, 512 * scale);
            let pixels = window_rgb(&mut wide, &picture);
            let pixel = |x: u32, y: u32| pixels[(y * scale * width + x * scale) as usize];
            assert_eq!(pixel(12, 12), [0, 255, 0], "{case:?} mapped cleanup");
            assert_eq!(pixel(72, 44), [255, 255, 0], "{case:?} depth over cleanup");

            assert_eq!(pixel(230, 32), [255, 0, 0], "{case:?} left mask sample");
            assert_eq!(pixel(272, 32), [0, 0, 255], "{case:?} right mask sample");
            assert!(
                bounds(&pixels, width, [255, 0, 255]).is_some(),
                "{case:?} extra geometry"
            );
        }
    }
}

#[test]
fn v2_later_pass_cleans_up_after_an_earlier_one() {
    let Some(gfx) = adapter() else {
        return;
    };
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Last {
        Full,
        DepthOnly,
        Narrow,
        Trailing,
    }
    let depth_only = Clear {
        colour_mask: false,
        depth: Some(0xff_ffff),
        ..v2_clear(MASK, [0; 3], false)
    };
    let run = |gpu: &mut Renderer, last| {
        gpu.push(Command::Clear(v2_clear(MAIN, [0, 0, 255], true)));
        let pass = |gpu: &mut Renderer, colour| {
            gpu.draw(&box_draw(pass_state(MASK, MASK, 0., 24, 31), MASK, colour));
        };
        pass(gpu, [255, 0, 0]);
        let first = copy_tile(gpu, MASK, 6, 1, Some(depth_only));
        let half = Rect { width: 32, ..MASK };
        gpu.draw(&box_draw(
            pass_state(MASK, half, 0., 24, 31),
            MASK,
            [255, 255, 0],
        ));
        let full = v2_clear(MASK, [0, 255, 0], true);
        let second = copy_tile(
            gpu,
            MASK,
            6,
            2,
            Some(match last {
                Last::Full => full,
                Last::DepthOnly | Last::Trailing => depth_only,
                Last::Narrow => v2_clear(Rect { width: 63, ..MASK }, [0, 255, 0], true),
            }),
        );
        let at = |x| Rect { x, y: 80, ..MASK };
        sample_tile(gpu, first, MASK, 6, at(128));
        sample_tile(gpu, second, MASK, 6, at(224));
        marker(gpu, &main_state(false, 0), 1.16, 0., false, [255, 0, 255]);
        if last == Last::Trailing {
            copy_tile(gpu, MASK, 6, 3, Some(full));
        }
        let copies = [first, second].map(|range| gpu.read_copy_wait(range).unwrap().rgba);
        let range = display_copy(gpu, MAIN, 4, main_state(false, 0));
        let picture = scanout(gpu, MAIN, range, 1, 0, WindowAspect::Standard);
        let standard = gpu.capture(picture.clone()).unwrap().rgb;
        (picture, standard, copies)
    };
    for last in [Last::Full, Last::DepthOnly, Last::Narrow, Last::Trailing] {
        let mut ordinary = Renderer::new(gfx.clone(), Options::default()).unwrap();
        let mut wide = Renderer::new(gfx.clone(), Options::default()).unwrap();
        wait(wide.configure_widescreen(WidescreenHud::Center, PresentationOptions::default()))
            .unwrap();
        let (_, standard, copies) = run(&mut ordinary, last);
        let (picture, wide_standard, wide_copies) = run(&mut wide, last);
        assert_eq!(wide_standard, standard, "{last:?}");
        assert_eq!(wide_copies, copies, "{last:?}");
        assert_eq!(picture.is_widened(), last == Last::Full, "{last:?}");
        let stats = wide.widescreen_statistics().unwrap();
        if last == Last::Full {
            assert_eq!(stats.widened, 1);
            let pixels = window_rgb(&mut wide, &picture);
            assert_eq!(pixels[512 * 12 + 12], [0, 255, 0], "mapped cleanup");
            for colour in [[255, 0, 0], [255, 255, 0], [255, 0, 255]] {
                assert!(bounds(&pixels, 512, colour).is_some(), "{colour:?}");
            }
        } else {
            let reasons: Vec<_> = stats.ineligible.keys().copied().collect();
            assert_eq!(reasons, ["incomplete offscreen cleanup"], "{last:?}");
        }
    }
}

#[test]
fn v2_offscreen_pass_beside_the_picture() {
    let Some(gfx) = adapter() else {
        return;
    };
    let tile = Rect {
        y: MAIN.height,
        ..MASK
    };
    let run = |gpu: &mut Renderer, first_line, filter| {
        gpu.push(Command::Clear(v2_clear(MAIN, [0, 0, 255], true)));
        // As wide as the picture, so wider than the copy, and never cleaned up.
        let scissor = Rect {
            y: first_line,
            height: tile.y + tile.height - first_line,
            ..MAIN
        };
        let view = Rect {
            height: tile.y + tile.height,
            ..MAIN
        };
        gpu.draw(&box_draw(
            pass_state(view, scissor, 0., 24, 31),
            view,
            [255, 0, 0],
        ));
        let mask = copy_tile(gpu, tile, 6, 1, None);
        marker(gpu, &main_state(false, 0), 1.16, 0., false, [255, 0, 255]);
        let at = Rect {
            x: 160,
            y: 20,
            ..MASK
        };
        sample_tile(gpu, mask, MASK, 6, at);
        let copy = gpu.read_copy_wait(mask).unwrap();
        let state = scene_state(MAIN.width, MAIN.height, &[(0x43, 1), (0x54, filter)]);
        let range = display_copy(gpu, MAIN, 2, state);
        let picture = scanout(gpu, MAIN, range, 1, 0, WindowAspect::Standard);
        let standard = gpu.capture(picture.clone()).unwrap().rgb;
        (picture, standard, copy.rgba)
    };
    for (first_line, filter, widened) in [
        (tile.y, 0, true),
        (tile.y - 1, 0, false),
        (tile.y, 1 << 6, false),
    ] {
        let case = (first_line, filter);
        let mut ordinary = Renderer::new(gfx.clone(), Options::default()).unwrap();
        let mut wide = Renderer::new(gfx.clone(), Options::default()).unwrap();
        wait(wide.configure_widescreen(WidescreenHud::Center, PresentationOptions::default()))
            .unwrap();
        let (_, standard, copy) = run(&mut ordinary, first_line, filter);
        let (picture, wide_standard, wide_copy) = run(&mut wide, first_line, filter);
        assert_eq!(wide_standard, standard, "{case:?}");
        assert_eq!(wide_copy, copy, "{case:?}");
        assert_eq!(picture.is_widened(), widened, "{case:?}");
        let stats = wide.widescreen_statistics().unwrap();
        if widened {
            assert_eq!(stats.widened, 1);
            let pixels = window_rgb(&mut wide, &picture);
            assert!(bounds(&pixels, 512, [255, 0, 0]).is_some(), "mask sample");
            assert!(
                bounds(&pixels, 512, [255, 0, 255]).is_some(),
                "extra geometry"
            );
        } else {
            let reason = "offscreen pass outside its region";
            assert_eq!(stats.ineligible, [(reason, 1)].into(), "{case:?}");
        }
    }
}

#[test]
fn v2_trailing_and_full_picture_copies() {
    let Some(gfx) = adapter() else {
        return;
    };
    let full = main_state(false, 0);
    for (rect, later_draw, expect, select_producer) in [
        (MASK, false, true, true),
        (MASK, false, true, false),
        (MAIN, false, false, true),
        (MAIN, true, false, true),
        (MASK, true, false, true),
    ] {
        let mut wide = Renderer::new(gfx.clone(), Options::default()).unwrap();
        wait(wide.configure_widescreen(WidescreenHud::Center, PresentationOptions::default()))
            .unwrap();
        wide.push(Command::Clear(v2_clear(MAIN, [0, 0, 255], true)));
        marker(&mut wide, &full, 1.16, 0., false, [255, 0, 255]);
        let clear = (rect.width < MAIN.width).then_some(v2_clear(rect, [0, 255, 0], true));
        let range = copy_tile(&mut wide, rect, 6, 1, clear);
        if later_draw {
            sample_tile(&mut wide, range, rect, 6, MASK);
        }
        let first = display_copy(&mut wide, MAIN, 2, full.clone());
        if select_producer {
            let picture = scanout(&mut wide, MAIN, first, 1, 0, WindowAspect::Standard);
            assert_eq!(picture.is_widened(), expect);
            if expect {
                let pixels = window_rgb(&mut wide, &picture);
                assert_eq!(pixels[512 * 12 + 12], [0, 255, 0]);
                assert!(bounds(&pixels, 512, [255, 0, 255]).is_some());
            } else {
                assert_eq!(
                    wide.widescreen_statistics().unwrap().ineligible["main-view copy"],
                    1
                );
            }
        }

        wide.push(Command::Clear(v2_clear(MAIN, [0; 3], true)));
        sample_tile(&mut wide, range, rect, 6, MASK);
        let second = display_copy(&mut wide, MAIN, 3, full.clone());
        assert!(!scanout(&mut wide, MAIN, second, 1, 0, WindowAspect::Standard).is_widened());
        assert_eq!(
            wide.widescreen_statistics().unwrap().ineligible["main-view texture dependency"],
            1
        );

        if !select_producer {
            wide.push(Command::Clear(v2_clear(MAIN, [0; 3], true)));
            let state = scene_state(64, 64, &[(0x43, 1), (0x30, 63), (0x31, 63)]);
            let mut offscreen = box_draw(state, MASK, [0; 3]);
            bind_copy(&mut offscreen, range, MASK, 6);
            wide.draw(&offscreen);
            let derived = copy_tile(&mut wide, MASK, 6, 6, Some(v2_clear(MASK, [0; 3], true)));
            sample_tile(&mut wide, derived, MASK, 6, MASK);
            let next = display_copy(&mut wide, MAIN, 7, full.clone());
            assert!(!scanout(&mut wide, MAIN, next, 1, 0, WindowAspect::Standard).is_widened());
            assert_eq!(
                wide.widescreen_statistics().unwrap().ineligible["main-view texture dependency"],
                2
            );
        }

        wide.push(Command::Clear(v2_clear(MAIN, [0; 3], true)));
        marker(&mut wide, &full, 1.16, 0., false, [255, 0, 255]);
        let third = display_copy(&mut wide, MAIN, 4, full.clone());
        assert!(scanout(&mut wide, MAIN, third, 1, 0, WindowAspect::Standard).is_widened());
    }
}

#[test]
fn copy_footprint_accounts_for_clamps_and_vertical_sampling() {
    let mut copy = Copy {
        pending_ram: false,
        state: scene_state(16, 8, &[(0x53, 1), (0x54, 1 << 6), (0x4e, 400)]),
        control: 1 << 14,
        rect: Rect {
            x: 0,
            y: 2,
            width: 16,
            height: 6,
        },
        destination: 0,
        stride: 32,
        range: None,
    };
    let span = |copy: &Copy| {
        let rect = copy.filter_footprint();
        rect.y..rect.y + rect.height
    };
    assert_eq!(span(&copy), 1..9);
    copy.control |= 1 << 10;
    assert_eq!(span(&copy), 1..8);
    copy.control |= 1;
    assert_eq!(span(&copy), 2..8);
    copy.control = 1 << 14 | 2;
    assert_eq!(span(&copy), 1..8);
}

/// The `Two` field of `v2_independent_passes_and_live_overlap` without read-backs, so one
/// batch holds the pass copies, the draws sampling them and the display copy.
fn two_passes(gpu: &mut Renderer) -> (Picture, Vec<u8>) {
    let full = main_state(false, 0);
    let mut initial = v2_clear(MAIN, [0, 0, 255], true);
    initial.depth = Some(0x3f_ffff);
    gpu.push(Command::Clear(initial));
    let silhouette_pass = pass_state(SILHOUETTE, SILHOUETTE, 0., 24, 31);
    gpu.draw(&box_draw(silhouette_pass, SILHOUETTE, [255; 3]));
    let silhouette = copy_tile(
        gpu,
        SILHOUETTE,
        0,
        1,
        Some(v2_clear(SILHOUETTE, [0; 3], true)),
    );
    let stage = pass_state(MASK, MASK, 0., 24, 31);
    gpu.draw(&box_draw(stage.clone(), MASK, [255, 0, 0]));
    let right = Rect {
        x: 32,
        width: MASK.width - 32,
        ..MASK
    };
    gpu.draw(&box_draw(stage, right, [0, 0, 255]));
    let mask = copy_tile(gpu, MASK, 5, 2, Some(v2_clear(MASK, [0, 255, 0], true)));
    sample_tile(
        gpu,
        mask,
        MASK,
        5,
        Rect {
            x: 160,
            y: 20,
            ..MASK
        },
    );
    marker(gpu, &full, 1.16, 0., false, [255, 0, 255]);
    let at = Rect {
        x: 256,
        y: 80,
        ..MASK
    };
    sample_tile(gpu, silhouette, SILHOUETTE, 0, at);
    let at = Rect {
        x: 4,
        y: 40,
        width: 8,
        height: 8,
    };
    let mut test = box_draw(main_state(false, 3), at, [255, 255, 0]);
    project_box(&mut test);
    gpu.draw(&test);
    let range = display_copy(gpu, MAIN, 3, full);
    let picture = scanout(gpu, MAIN, range, 1, 0, WindowAspect::Standard);
    let standard = gpu.capture(picture.clone()).unwrap().rgb;
    (picture, standard)
}

#[test]
fn batched_window_images_sample_guest_copies_in_recording_order() {
    let Some(gfx) = adapter() else {
        return;
    };
    let options = Options {
        scale: 1,
        efb_readbacks: false,
    };
    for presentation in [
        PresentationOptions::default(),
        PresentationOptions {
            msaa: 4,
            ..Default::default()
        },
    ] {
        let configure = |gpu: &mut Renderer| {
            wait(gpu.configure_widescreen(WidescreenHud::Center, presentation)).unwrap();
        };
        let mut immediate = Renderer::new(gfx.clone(), options).unwrap();
        configure(&mut immediate);
        let (picture, standard) = two_passes(&mut immediate);
        assert!(picture.is_widened());
        let expected = window_rgb(&mut immediate, &picture);
        assert_eq!(expected[512 * 32 + 230], [255, 0, 0], "left mask sample");
        assert_eq!(expected[512 * 32 + 272], [0, 0, 255], "right mask sample");
        let alone = immediate.statistics();
        assert_eq!(alone.submits, alone.command_buffers);

        // Window images made after batching starts join the batch, and so do those made before.
        let mut before = Renderer::new(gfx.clone(), options).unwrap();
        before.batch_field_submissions();
        configure(&mut before);
        let mut after = Renderer::new(gfx.clone(), options).unwrap();
        configure(&mut after);
        after.batch_field_submissions();
        for gpu in [&mut before, &mut after] {
            let (picture, batched_standard) = two_passes(gpu);
            assert!(picture.is_widened());
            assert_eq!(batched_standard, standard, "{presentation:?}");
            // Presenting to a target submits the batch before this test copies the target.
            assert_eq!(window_rgb(gpu, &picture), expected, "{presentation:?}");
            // One submission at the field's presentation and one for the window target, each
            // one command buffer with the wide image's work in it.
            let batched = gpu.statistics();
            assert_eq!(batched.submits, 2, "{presentation:?}");
            assert_eq!(batched.command_buffers, 2, "{presentation:?}");
        }
    }
}

#[test]
fn final_picture_uses_the_resolved_anamorphic_or_widened_source_size() {
    use alchemii_gpu::Presenter;
    use alchemii_render::display::{Filter, Fit, Options as FilterOptions};

    let Some(gfx) = adapter() else {
        return;
    };
    for scale in [1, 2] {
        for synthesized in [false, true] {
            let mut gpu = Renderer::new(
                gfx.clone(),
                Options {
                    scale,
                    efb_readbacks: false,
                },
            )
            .unwrap();
            let options = PresentationOptions {
                msaa: 4,
                ..Default::default()
            };
            if synthesized {
                wait(gpu.configure_widescreen(WidescreenHud::Center, options)).unwrap();
            } else {
                wait(gpu.configure_presentation(options)).unwrap();
            }
            clear(&mut gpu, WIDE_SOURCE, [10, 20, 40], Some(0xffffff));
            let state = project(48., 1., [0, 71], 1);
            marker(&mut gpu, &state, 0.12, 0.14, false, [196, 124, 44]);
            let range = display_copy(&mut gpu, WIDE_SOURCE, 1, state);
            let aspect = if synthesized {
                WindowAspect::Standard
            } else {
                WindowAspect::Anamorphic
            };
            let picture = scanout(&mut gpu, WIDE_SOURCE, range, 1, 0, aspect);
            let display = picture.for_display(None).unwrap();
            let expected = window_rgba(&mut gpu, &picture);
            let source_width = if synthesized { 64 } else { 48 } * scale as usize;
            let source_height = 36 * scale as usize;
            assert_eq!(display.size(), [source_width, source_height]);
            assert_eq!(picture.is_widened(), synthesized);

            // Whole multiples count the picture's lines, so both sources fit alike.
            let output = [200, 140];
            let viewport = display.viewport(output, true, Fit::Whole);
            assert_eq!(
                viewport,
                if scale == 1 {
                    [4.0, 16.0, 192.0, 108.0]
                } else {
                    [36.0, 34.0, 128.0, 72.0]
                }
            );
            let target = OwnedTexture::new(
                &gfx,
                TextureDesc::new(output[0], output[1], Roles::TARGET | Roles::COPY_SOURCE),
            );
            let mut presenter = Presenter::new(&gfx);
            presenter.set_filter(FilterOptions {
                filter: Filter::Nearest,
                ..FilterOptions::default()
            });
            presenter.present_display_in(&display, target.id, target.format(), viewport);
            let actual = gpu_test::read_texture(&gfx, target.id, output);
            let [left, top, width, height] = viewport.map(|v| v as usize);
            for y in 0..height {
                let sy = (2 * y + 1) * source_height / (2 * height);
                for x in 0..width {
                    let sx = (2 * x + 1) * source_width / (2 * width);
                    let at = ((top + y) * output[0] as usize + left + x) * 4;
                    let sample = (sy * source_width + sx) * 4;
                    assert_eq!(
                        &actual[at..at + 4],
                        &expected[sample..sample + 4],
                        "scale {scale}, synthesized {synthesized}, at {x},{y}"
                    );
                }
            }
        }
    }
}
