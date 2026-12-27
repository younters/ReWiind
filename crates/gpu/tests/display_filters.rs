//! Item 9's synthetic final-picture checks against native presentation targets.
#![cfg(not(target_arch = "wasm32"))]
#![cfg_attr(test, allow(clippy::unwrap_used))]

#[path = "support/mod.rs"]
mod gpu_test;

#[path = "support/fsr1.rs"]
mod fsr1;

use alchemii_gfx::{Backend, Roles, TextureDesc};
use alchemii_gpu::{DisplayPicture, OwnedTexture, Presenter};
use alchemii_render::display::{Filter, Fit, Options};

const SOURCE: [u32; 2] = [32, 24];

struct TestDisplay<B: Backend> {
    gfx: B,
    presenter: Presenter<B>,
    /// Allowed error, in output levels, of a sample the texture unit filters.
    blended: f64,
}

/// One level of rounding error. With `sub_texel_bits` of sub-texel precision, each axis's
/// weight may also be off by two steps of 2^-bits (the quantized position, then the
/// unit's own weight rounding), each step worth 1/2^bits of the 0–255 range. V3D 7.1
/// (8 bits, Mesa 26.2.8) was off by at most 3 levels, 3.22 from the unrounded value.
fn blended_tolerance(sub_texel_bits: Option<u32>) -> f64 {
    sub_texel_bits.map_or(1.0, |bits| {
        1.0 + 2.0 * 2.0 * 255.0 / f64::from(1u32 << bits)
    })
}

impl<B: Backend> TestDisplay<B> {
    fn new(gfx: B, sub_texel_bits: Option<u32>) -> Self {
        Self {
            presenter: Presenter::new(&gfx),
            gfx,
            blended: blended_tolerance(sub_texel_bits),
        }
    }

    fn draw(
        &mut self,
        rgb: &[u8],
        size: [u32; 2],
        output: [u32; 2],
        viewport: Option<[f32; 4]>,
        filter: Filter,
        sharpness: f32,
    ) -> Vec<u8> {
        let picture = DisplayPicture::from_rgb(&self.gfx, size, rgb);
        self.presenter.set_filter(Options {
            filter,
            sharpness,
            ..Options::default()
        });
        let target = OwnedTexture::new(
            &self.gfx,
            TextureDesc::new(output[0], output[1], Roles::TARGET | Roles::COPY_SOURCE),
        );
        let viewport = viewport.unwrap_or_else(|| picture.viewport(output, false, Fit::Fill));
        self.presenter
            .present_display_in(&picture, target.id, target.format(), viewport);
        let pixels = gpu_test::read_texture(&self.gfx, target.id, output);
        alchemii_gpu::retire_dropped_textures();
        pixels
    }
}

fn rgb(size: [u32; 2], sample: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((size[0] * size[1] * 3) as usize);
    for y in 0..size[1] {
        for x in 0..size[0] {
            pixels.extend(sample(x, y));
        }
    }
    pixels
}

fn weights(index: u32, from: u32, to: u32, filter: Filter) -> Vec<(usize, f64)> {
    let from = f64::from(from);
    let to = f64::from(to);
    let i = f64::from(index);
    let centre = (i + 0.5) * from / to;
    let clamp = |value: f64| value.clamp(0.0, from - 1.0) as usize;
    match filter {
        Filter::Nearest => vec![(clamp(centre.floor()), 1.0)],
        Filter::Bilinear => {
            let left = (centre - 0.5).floor();
            let fraction = centre - 0.5 - left;
            vec![(clamp(left), 1.0 - fraction), (clamp(left + 1.0), fraction)]
        }
        Filter::SharpBilinear => {
            let left = i * from / to;
            let right = (i + 1.0) * from / to;
            (left.floor() as usize..right.ceil() as usize)
                .map(|texel| {
                    let a = texel as f64;
                    (texel, ((a + 1.0).min(right) - a.max(left)) * to / from)
                })
                .collect()
        }
        Filter::Spatial => unreachable!(),
    }
}

fn check_pixels(
    source: &[u8],
    size: [u32; 2],
    pixels: &[u8],
    output: [u32; 2],
    [left, top, width, height]: [u32; 4],
    filter: Filter,
    blended: f64,
) {
    let [sw, sh] = size;
    let integral_sharp =
        filter == Filter::SharpBilinear && width.is_multiple_of(sw) && height.is_multiple_of(sh);
    let tolerance = if filter == Filter::Nearest || integral_sharp {
        0.0
    } else {
        blended
    };
    for (i, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        let x = i as u32 % output[0];
        let y = i as u32 / output[0];
        assert_eq!(pixel[3], 255);
        if !(left..left + width).contains(&x) || !(top..top + height).contains(&y) {
            assert_eq!(*pixel, [0, 0, 0, 255], "{filter:?} bars at {x},{y}");
            continue;
        }
        let rows = weights(y - top, sh, height, filter);
        let cols = weights(x - left, sw, width, filter);
        for (channel, &actual) in pixel[..3].iter().enumerate() {
            let mut expected = 0.0;
            for &(row, wy) in &rows {
                for &(col, wx) in &cols {
                    expected +=
                        f64::from(source[(row * sw as usize + col) * 3 + channel]) * wx * wy;
                }
            }
            assert!(
                (f64::from(actual) - expected.round()).abs() <= tolerance,
                "{filter:?} {output:?} at {x},{y} channel {channel}: {actual} vs {expected}",
            );
        }
    }
}

fn fixture_sizes() -> [[u32; 2]; 7] {
    [
        [32, 24],
        [64, 48],
        [96, 72],
        [128, 96],
        [48, 36],
        [80, 60],
        [24, 18],
    ]
}

fn standard<B: Backend>(display: &mut TestDisplay<B>) {
    let checker = rgb(SOURCE, |x, y| [((x ^ y) & 1) as u8 * 255; 3]);
    let grid = rgb(SOURCE, |x, y| {
        if x % 5 == 2 || y % 5 == 2 {
            [240, 32, 56]
        } else {
            [13, 220, 32]
        }
    });
    let gradient = rgb(SOURCE, |x, _| [((x * 255) / 31) as u8; 3]);
    let step = rgb(SOURCE, |x, _| [if x >= 13 { 224 } else { 32 }; 3]);
    for source in [&checker, &grid, &gradient, &step] {
        for filter in [Filter::Nearest, Filter::Bilinear, Filter::SharpBilinear] {
            for output in fixture_sizes() {
                let actual = display.draw(source, SOURCE, output, None, filter, 0.5);
                check_pixels(
                    source,
                    SOURCE,
                    &actual,
                    output,
                    [0, 0, output[0], output[1]],
                    filter,
                    display.blended,
                );
            }
            let actual = display.draw(
                source,
                SOURCE,
                [43, 19],
                Some([0.0, 0.0, 43.0, 19.0]),
                filter,
                0.5,
            );
            check_pixels(
                source,
                SOURCE,
                &actual,
                [43, 19],
                [0, 0, 43, 19],
                filter,
                display.blended,
            );
        }
        // Metal's Spatial is MetalFX, which falls back to Sharp bilinear (and only the
        // presenter thread runs MetalFX at all).
        let fallback = if B::KIND.language == alchemii_gfx::Language::Msl {
            Filter::SharpBilinear
        } else {
            Filter::Bilinear
        };
        for output in [[32, 24], [24, 18]] {
            let actual = display.draw(source, SOURCE, output, None, Filter::Spatial, 1.0);
            let baseline = display.draw(source, SOURCE, output, None, fallback, 0.0);
            assert_eq!(actual, baseline, "Spatial bypass at {output:?}");
        }
    }
}

/// Exact bright area for y <= slope * x + offset inside an output pixel.
fn coverage(x: u32, y: u32, scale: f64, slope: f64, offset: f64) -> f64 {
    let x0 = f64::from(x) / scale;
    let x1 = x0 + 1.0 / scale;
    let y0 = f64::from(y) / scale;
    let y1 = y0 + 1.0 / scale;
    let integral = |y: f64| {
        let square = |x: f64| (slope * x + offset - y).max(0.0).powi(2);
        (square(x1) - square(x0)) / (2.0 * slope)
    };
    ((integral(y0) - integral(y1)) * scale * scale).clamp(0.0, 1.0)
}

fn gray(pixels: &[u8]) -> impl Iterator<Item = u8> {
    pixels.as_chunks::<4>().0.iter().map(|pixel| pixel[0])
}

/// Item 9's edges for Spatial: FSR 1.0, or with `browser` the browser's shader.
fn spatial_edges<B: Backend>(display: &mut TestDisplay<B>, browser: bool) {
    display.presenter.use_browser_spatial(browser);
    for [w, h] in [[64, 48], [80, 60], [96, 72], [128, 96]] {
        let scale = f64::from(w) / f64::from(SOURCE[0]);
        let viewport = Some([0.0, 0.0, w as f32, h as f32]);
        for strength in [0.0, 0.5, 1.0] {
            // EASU stays between the step's colours; RCAS overshoots them by design.
            let overshoot = if browser { 2 } else { (17.0 * strength) as u8 };
            for slope in [0.5, 2.0 / 3.0] {
                let mut errors = [0.0; 2];
                for offset in [1.15, 1.4, 1.65, 1.9] {
                    let source = rgb(SOURCE, |x, y| {
                        [if f64::from(y) + 0.5 <= slope * (f64::from(x) + 0.5) + offset {
                            224
                        } else {
                            32
                        }; 3]
                    });
                    let actual =
                        display.draw(&source, SOURCE, [w, h], viewport, Filter::Spatial, strength);
                    let baseline =
                        display.draw(&source, SOURCE, [w, h], viewport, Filter::Nearest, 0.0);
                    let mut first_bright = 0;
                    for (y, row) in gray(&actual)
                        .collect::<Vec<_>>()
                        .chunks_exact(w as usize)
                        .enumerate()
                    {
                        let bright = row.partition_point(|&v| v < 128);
                        assert!(
                            row[bright..].iter().all(|&v| v >= 128),
                            "multiple crossings"
                        );
                        assert!(bright >= first_bright, "disconnected bright region");
                        first_bright = bright;
                        for (x, &pixel) in row.iter().enumerate() {
                            assert!((32 - overshoot..=224 + overshoot).contains(&pixel));
                            let distance = ((y as f64 + 0.5) / scale
                                - (x as f64 + 0.5) / scale * slope
                                - offset)
                                / (1.0_f64 + slope * slope).sqrt();
                            if distance.abs() < 2.0 {
                                let reference = 32.0
                                    + 192.0 * coverage(x as u32, y as u32, scale, slope, offset);
                                errors[0] += (f64::from(pixel) - reference).abs();
                                errors[1] += (f64::from(baseline[(y * w as usize + x) * 4])
                                    - reference)
                                    .abs();
                            }
                            if distance.abs() > 4.0 {
                                assert_eq!(pixel, if distance < 0.0 { 224 } else { 32 });
                            }
                        }
                    }
                }
                assert!(
                    errors[0] < errors[1],
                    "{scale}× slope {slope} sharpness {strength}: {errors:?}"
                );
            }
            for horizontal in [false, true] {
                let source = rgb(SOURCE, |x, y| {
                    [if (if horizontal { y } else { x }) >= 12 {
                        224
                    } else {
                        32
                    }; 3]
                });
                let actual =
                    display.draw(&source, SOURCE, [w, h], viewport, Filter::Spatial, strength);
                let axis: Vec<_> = if horizontal {
                    gray(&actual).step_by(w as usize).collect()
                } else {
                    gray(&actual).take(w as usize).collect()
                };
                assert!(
                    axis.windows(2)
                        .map(|pair| [pair[0], pair[1]].map(|v| v.clamp(32, 224)))
                        .all(|[a, b]| a <= b.saturating_add(2))
                );
            }
        }
        let gradient = rgb(SOURCE, |x, _| [(x * 255 / 31) as u8; 3]);
        let grid = rgb(SOURCE, |x, y| {
            [if x % 5 == 2 || y % 5 == 2 { 224 } else { 32 }; 3]
        });
        for strength in [0.0, 0.5, 1.0] {
            // Full sharpening enlarges the rounding of the 8-bit picture it reads, up to 4x.
            let rounding = if strength == 1.0 && !browser { 4 } else { 1 };
            let actual = display.draw(
                &gradient,
                SOURCE,
                [w, h],
                viewport,
                Filter::Spatial,
                strength,
            );
            assert!(
                actual.chunks_exact(w as usize * 4).all(|row| {
                    row.as_chunks::<4>()
                        .0
                        .windows(2)
                        .all(|p| p[0][0] <= p[1][0].saturating_add(rounding))
                }),
                "{scale}× Spatial gradient"
            );
            let actual = display.draw(&grid, SOURCE, [w, h], viewport, Filter::Spatial, strength);
            let pixel = |x: u32, y: u32| {
                let x = ((f64::from(x) + 0.5) * scale) as usize;
                let y = ((f64::from(y) + 0.5) * scale) as usize;
                actual[(y * w as usize + x) * 4]
            };
            for line in [2, 7, 12, 17, 22] {
                assert!(pixel(line, 4) >= pixel(line + 1, 4).saturating_add(48));
                assert!(pixel(4, line) >= pixel(4, line + 1).saturating_add(48));
            }
        }
        let source = rgb(SOURCE, |x, _| {
            [(32.0 + 48.0 * (f64::from(x) - 13.0).clamp(0.0, 4.0)) as u8; 3]
        });
        let soft = |pixels: &[u8]| {
            let row: Vec<_> = gray(pixels).take(w as usize).collect();
            let crossing = |level| {
                let i = row.partition_point(|&v| v < level);
                (i - 1) as f64 + f64::from(level - row[i - 1]) / f64::from(row[i] - row[i - 1])
            };
            crossing(176) - crossing(80)
        };
        let steepest = |pixels: &[u8]| {
            let row: Vec<_> = gray(pixels).take(w as usize).collect();
            row.windows(2).map(|pair| pair[1].abs_diff(pair[0])).max()
        };
        let unsharpened = display.draw(&source, SOURCE, [w, h], viewport, Filter::Spatial, 0.0);
        let sharpened = display.draw(&source, SOURCE, [w, h], viewport, Filter::Spatial, 1.0);
        assert!(
            steepest(&sharpened) > steepest(&unsharpened),
            "{scale}× soft step"
        );
        if browser {
            assert!(soft(&sharpened) < soft(&unsharpened), "{scale}× soft step");
        }
    }
    display.presenter.use_browser_spatial(false);
}

/// The emitted FSR 1.0 passes against the plain CPU version of AMD's code, on small pictures.
/// At sharpness 0 the target holds the EASU pass alone, which is also what RCAS reads, so
/// each pass is compared by itself, within one level of rounding.
fn fsr1_reference<B: Backend>(display: &mut TestDisplay<B>) {
    let mut noise = 0x2545_f491_u32;
    let mut random = || {
        noise ^= noise << 13;
        noise ^= noise >> 17;
        noise ^= noise << 5;
        noise.to_le_bytes()
    };
    let random: Vec<[u8; 3]> = (0..SOURCE[0] * SOURCE[1])
        .map(|_| {
            let [r, g, b, _] = random();
            [r, g, b]
        })
        .collect();
    let pictures = [
        (
            "checkerboard",
            rgb(SOURCE, |x, y| [((x ^ y) & 1) as u8 * 255; 3]),
        ),
        (
            "grid",
            rgb(SOURCE, |x, y| {
                if x % 5 == 2 || y % 5 == 2 {
                    [240, 32, 56]
                } else {
                    [13, 220, 32]
                }
            }),
        ),
        (
            "gradient",
            rgb(SOURCE, |x, y| {
                [(x * 8) as u8, (y * 10) as u8, (255 - x * 4) as u8]
            }),
        ),
        (
            "oblique edge",
            rgb(SOURCE, |x, y| {
                if 3 * y > 2 * x + 7 {
                    [224, 180, 20]
                } else {
                    [32, 40, 90]
                }
            }),
        ),
        (
            "dots on black and white",
            rgb(SOURCE, |x, y| {
                let dot = x % 4 == 1 && y % 4 == 1;
                [if dot == (x < 16) { 255 } else { 0 }; 3]
            }),
        ),
        (
            "noise",
            rgb(SOURCE, |x, y| random[(y * SOURCE[0] + x) as usize]),
        ),
    ];
    let image = |[w, h]: [u32; 2], pixels: &[u8], stride: usize| fsr1::Image {
        size: [w as usize, h as usize],
        texels: pixels
            .chunks_exact(stride)
            .map(|p| [0, 1, 2].map(|i| f32::from(p[i]) / 255.0))
            .collect(),
    };
    for (name, source) in &pictures {
        for output in [[48, 36], [64, 48], [96, 72], [64, 24], [144, 108]] {
            let viewport = Some([0.0, 0.0, output[0] as f32, output[1] as f32]);
            let easu = display.draw(source, SOURCE, output, viewport, Filter::Spatial, 0.0);
            let enlarged = image(output, &easu, 4);
            for sharpness in [0.0, 0.5, 1.0] {
                let (actual, expected) = if sharpness == 0.0 {
                    let size = output.map(|v| v as usize);
                    (easu.clone(), fsr1::easu(&image(SOURCE, source, 3), size))
                } else {
                    let filter = Filter::Spatial;
                    (
                        display.draw(source, SOURCE, output, viewport, filter, sharpness),
                        fsr1::rcas(&enlarged, sharpness),
                    )
                };
                let expected = expected.quantized();
                for (i, (pixel, want)) in actual
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(&expected.texels)
                    .enumerate()
                {
                    let want = want.map(|v| (v * 255.0).round() as u8);
                    assert!(
                        (0..3).all(|c| pixel[c].abs_diff(want[c]) <= 1) && pixel[3] == 255,
                        "{name} to {output:?}, sharpness {sharpness}, at {},{}: {pixel:?} vs {want:?}",
                        i as u32 % output[0],
                        i as u32 / output[0],
                    );
                }
            }
        }
    }
}

/// Replays the same CPU-authored XFB fields for every filter, also drawing the last
/// woven picture at a new size during a run. Capture stays on the original fields.
fn oracle_and_overlay<B: Backend>(display: &mut TestDisplay<B>) {
    use alchemii_gfx::{List, PassDesc, Start, Texture};
    use alchemii_gpu::{Options as RendererOptions, Renderer};
    use alchemii_render::{Command, Frame, Present};
    use sha2::{Digest as _, Sha256};

    let mut reference = None;
    for (filter, sharpness) in [
        (Filter::Nearest, 0.5),
        (Filter::Bilinear, 0.5),
        (Filter::SharpBilinear, 0.5),
        (Filter::Spatial, 0.0),
        (Filter::Spatial, 0.5),
        (Filter::Spatial, 1.0),
    ] {
        let gfx = &display.gfx;
        let mut renderer = Renderer::new(
            gfx.clone(),
            RendererOptions {
                scale: 1,
                efb_readbacks: false,
            },
        )
        .unwrap();
        let mut previous = None;
        let mut captures = Vec::new();
        display.presenter.set_filter(Options {
            filter,
            sharpness,
            ..Options::default()
        });
        for number in 0..6 {
            let mut yuyv = Vec::new();
            for row in 0..12 {
                yuyv.extend([16 + (row * 12 + number) as u8, 128, 224 - row as u8, 128].repeat(16));
            }
            let field = renderer
                .push(Command::Present(Present {
                    frame: Frame {
                        number,
                        time: number * 1000,
                        field_cycles: 1000,
                        width: 32,
                        height: 12,
                        even: number % 2 != 0,
                        interlaced: true,
                        rgb: Vec::new(),
                    },
                    range: None,
                    stride: 64,
                    yuyv: Some(yuyv),
                    bands: Vec::new(),
                }))
                .expect("fixture field");
            if let Some(picture) = field.for_display(previous.as_ref()) {
                let sizes: &[[u32; 2]] = if number == 3 {
                    &[[80, 60], [64, 48]]
                } else {
                    &[[80, 60]]
                };
                for &[w, h] in sizes {
                    let target = OwnedTexture::new(
                        gfx,
                        TextureDesc::new(w, h, Roles::TARGET | Roles::COPY_SOURCE),
                    );
                    let overlay = OwnedTexture::new(
                        gfx,
                        TextureDesc::new(w, h, Roles::TARGET | Roles::SAMPLED),
                    );
                    let mut list = List::new();
                    let mut pass = PassDesc::load(overlay.id, Texture::NONE);
                    let marker = [128, 80, 222, 255];
                    pass.colour_start = Start::Clear;
                    pass.clear_colour = marker.map(|v| f64::from(v) / 255.0);
                    list.pass(pass);
                    list.end_pass();
                    gfx.submit(&list);
                    let viewport = picture.viewport([w, h], false, Fit::Fill);
                    let display_overlay = number == 3;
                    if number == 3 && w == 64 {
                        display.presenter.set_filter(Options {
                            filter: Filter::Spatial,
                            sharpness: 1.0 - sharpness,
                            ..Options::default()
                        });
                    }
                    display.presenter.present_display_over(
                        &picture,
                        target.id,
                        target.format(),
                        viewport,
                        display_overlay.then_some(overlay.id),
                    );
                    if display_overlay {
                        let pixels = gpu_test::read_texture(gfx, target.id, [w, h]);
                        assert!(
                            pixels
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .all(|pixel| *pixel == marker)
                        );
                    }
                    display.presenter.set_filter(Options {
                        filter,
                        sharpness,
                        ..Options::default()
                    });
                }
            }
            let captured = renderer.capture(field.clone()).unwrap();
            captures.push((
                captured.number,
                captured.time,
                captured.field_cycles,
                captured.even,
                Sha256::digest(&captured.rgb),
                captured.rgb,
            ));
            previous = Some(field);
            alchemii_gpu::retire_dropped_textures();
        }
        if let Some(reference) = &reference {
            assert_eq!(
                &captures, reference,
                "exact field oracle with {filter:?} {sharpness}"
            );
        } else {
            reference = Some(captures);
        }
    }
}

fn write_samples<B: Backend>(display: &mut TestDisplay<B>, path: &std::path::Path) {
    let source = rgb([96, 72], |x, y| match (x < 48, y < 36) {
        (true, true) => [((x ^ y) & 1) as u8 * 224; 3],
        (false, true) => {
            if x % 5 == 0 || y % 5 == 0 {
                [243, 210, 88]
            } else {
                [20, 39, 62]
            }
        }
        (true, false) => [if y - 36 > x * 2 / 3 { 224 } else { 32 }; 3],
        (false, false) => [((x - 48) * 255 / 47) as u8; 3],
    });
    std::fs::create_dir_all(path).unwrap();
    for (name, filter) in [
        ("nearest", Filter::Nearest),
        ("bilinear", Filter::Bilinear),
        ("sharp-bilinear", Filter::SharpBilinear),
        ("spatial", Filter::Spatial),
    ] {
        for (scale, [w, h]) in [("2.5x", [240, 180]), ("4x", [384, 288])] {
            let pixels = display.draw(&source, [96, 72], [w, h], None, filter, 1.0);
            let file = std::fs::File::create(path.join(format!("{name}-{scale}.png"))).unwrap();
            let mut encoder = png::Encoder::new(file, w, h);
            encoder.set_color(png::ColorType::Rgba);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
        }
    }
}

/// `sub_texel_bits` is the device's filter weight precision where it is coarse enough to
/// matter (Vulkan's `subTexelPrecisionBits`); Metal and WebGPU keep the tight tolerance.
fn check<B: Backend>(gfx: B, backend: &str, sub_texel_bits: Option<u32>) {
    let mut display = TestDisplay::new(gfx, sub_texel_bits);
    standard(&mut display);
    // The Spatial shader; Metal uses MetalFX instead.
    if B::KIND.language != alchemii_gfx::Language::Msl {
        fsr1_reference(&mut display);
        spatial_edges(&mut display, false);
        spatial_edges(&mut display, true);
    }
    oracle_and_overlay(&mut display);
    if let Some(base) = std::env::var_os("ALCHEMII_DISPLAY_FILTER_IMAGES") {
        let path = std::path::PathBuf::from(base);
        write_samples(&mut display, &path.join(backend));
        use alchemii_shader::{Utility, utility_msl, utility_wgsl};
        for (kind, name) in [
            (Utility::DisplayNearest, "nearest"),
            (Utility::DisplaySharp, "sharp-bilinear"),
            (Utility::DisplaySpatial, "spatial"),
            (Utility::Present, "bilinear"),
        ] {
            std::fs::write(path.join(format!("{name}.wgsl")), utility_wgsl(kind)).unwrap();
            std::fs::write(path.join(format!("{name}.metal")), utility_msl(kind)).unwrap();
        }
    }
}

#[test]
fn final_picture_filters() {
    if std::env::var("ALCHEMII_DESKTOP_GFX").is_ok_and(|v| v == "vulkan")
        || !cfg!(target_os = "macos")
    {
        let device = alchemii_vulkan::Device::new(&alchemii_vulkan::Options::for_build());
        let vulkan = |device: alchemii_vulkan::Device| {
            let bits = device.limits().sub_texel_precision_bits;
            check(
                alchemii_vulkan::Vulkan::new(std::sync::Arc::new(device)),
                "vulkan",
                Some(bits),
            );
        };
        if std::env::var_os("ALCHEMII_DESKTOP_GFX").is_some() {
            vulkan(device.unwrap());
        } else if let Ok(device) = device {
            vulkan(device);
        } else {
            eprintln!("display filters skipped: no Vulkan device");
        }
    } else if let Some(gfx) = gpu_test::gfx() {
        check(gfx, "metal", None);
    } else {
        eprintln!("display filters skipped: no Metal device");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn metal_presenter_thread_uses_filter_parameters() {
    let Some(gfx) = gpu_test::gfx() else {
        eprintln!("display filters skipped: no Metal device");
        return;
    };
    let source = rgb(SOURCE, |x, y| [((x ^ y) & 1) as u8 * 255; 3]);
    let picture = DisplayPicture::from_rgb(&gfx, SOURCE, &source);
    let mut presenter = Presenter::new(&gfx);
    let output = [80, 60];
    gfx.set_canvas(output[0], output[1]);
    for filter in [Filter::Nearest, Filter::SharpBilinear] {
        presenter.set_filter(Options {
            filter,
            sharpness: 0.5,
            ..Options::default()
        });
        let surface = gfx.acquire_surface();
        let viewport = picture.viewport(output, false, Fit::Fill);
        presenter.present_display_in(&picture, surface, alchemii_gfx::Format::Bgra8, viewport);
        let (pixels, pitch) = gfx.surface_pixels(surface).unwrap();
        let compact = pixels
            .chunks_exact(pitch as usize)
            .flat_map(|row| row[..output[0] as usize * 4].iter().copied())
            .collect::<Vec<_>>();
        gfx.release_surface(surface);
        // The checkerboard is grayscale, so swapping the red and blue channels is immaterial.
        check_pixels(
            &source,
            SOURCE,
            &compact,
            output,
            viewport.map(|v| v as u32),
            filter,
            1.0,
        );
    }
}

/// Off the presenter thread Metal draws Spatial as Sharp bilinear, so this now times that
/// pipeline; MetalFX itself is timed by `alchemii-metal`'s `metalfx_spatial_cost`.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "standalone 4K GPU timing run"]
fn metal_spatial_4k_cost() {
    let gfx = gpu_test::gfx().expect("Metal display fixture device");
    let rgb = rgb([960, 540], |x, y| {
        let edge = if y * 20 < 11 * x + 420 { 32 } else { 224 };
        if y > 390 && x < 480 && (x % 12 == 0 || y % 10 == 0) {
            [242, 209, 80]
        } else if y > 350 && x > 480 {
            [32 + 48 * x.saturating_sub(610).min(4) as u8; 3]
        } else {
            [edge; 3]
        }
    });
    let source = DisplayPicture::from_rgb(&gfx, [960, 540], &rgb);
    gfx.wait(gfx.submit(&alchemii_gfx::List::new()));
    let target = OwnedTexture::new(
        &gfx,
        TextureDesc {
            format: alchemii_gfx::Format::Bgra8,
            ..TextureDesc::new(3840, 2160, Roles::TARGET)
        },
    );
    let mut presenter = Presenter::new(&gfx);
    presenter.set_filter(Options {
        filter: Filter::Spatial,
        sharpness: 1.0,
        ..Options::default()
    });
    let mut ms = Vec::with_capacity(600);
    for i in 0..664 {
        let serial = presenter.present_display_in(
            &source,
            target.id,
            target.format(),
            [0.0, 0.0, 3840.0, 2160.0],
        );
        let duration = gfx
            .submission_gpu_seconds(serial)
            .expect("GPU command buffer timestamps");
        gfx.wait(serial);
        if i >= 64 {
            ms.push(duration * 1000.0);
        }
    }
    ms.sort_by(f64::total_cmp);
    println!(
        "Metal 4K Spatial: {} frames, p50 {:.3} ms, p95 {:.3} ms, max {:.3} ms",
        ms.len(),
        ms[299],
        ms[569],
        ms[599]
    );
    assert!(ms[569] <= 1.0, "4K p95 exceeds the spec's Metal budget");
}

/// The time the kernel has charged this process's rendering, from `/proc/self/fdinfo` (Linux
/// DRM usage statistics), in nanoseconds. V3D and Apple GPUs name their engines differently.
#[cfg(target_os = "linux")]
fn render_engine_ns() -> u64 {
    let mut total = 0;
    let mut clients = std::collections::HashSet::new();
    for entry in std::fs::read_dir("/proc/self/fdinfo").expect("fdinfo") {
        let Ok(text) = std::fs::read_to_string(entry.expect("fdinfo entry").path()) else {
            continue;
        };
        let field = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
                .map(str::trim)
        };
        // Descriptors of one client all report its totals.
        if !field("drm-client-id").is_some_and(|id| clients.insert(id.to_owned())) {
            continue;
        }
        for engine in ["render", "bin", "fragment", "vertex"] {
            total += field(&format!("drm-engine-{engine}"))
                .and_then(|value| value.trim_end_matches("ns").trim().parse::<u64>().ok())
                .unwrap_or(0);
        }
    }
    total
}

/// Item 9's cost fixture through each filter at 1920 × 1080 and 3840 × 2160. Vulkan has no
/// command buffer timestamps here, so each picture is timed by the engine time the kernel
/// charges for its submission, which is submitted and awaited alone. `ALCHEMII_DISPLAY_FILTER`
/// (`nearest`, `bilinear`, `sharp-bilinear`, `spatial`) times one filter only. On V3D,
/// Spatial has a 3 ms p95 budget at 1920 × 1080.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "standalone GPU timing run"]
fn vulkan_filter_cost() {
    let gfx = gpu_test::gfx().expect("Vulkan display fixture device");
    let rgb = rgb([960, 540], |x, y| {
        let edge = if y * 20 < 11 * x + 420 { 32 } else { 224 };
        if y > 390 && x < 480 && (x % 12 == 0 || y % 10 == 0) {
            [242, 209, 80]
        } else if y > 350 && x > 480 {
            [32 + 48 * x.saturating_sub(610).min(4) as u8; 3]
        } else {
            [edge; 3]
        }
    });
    let source = DisplayPicture::from_rgb(&gfx, [960, 540], &rgb);
    gfx.wait(gfx.submit(&alchemii_gfx::List::new()));
    let only = std::env::var("ALCHEMII_DISPLAY_FILTER").ok();
    let mut spatial_1080p = 0.0;
    for [width, height] in [[1920, 1080], [3840, 2160]] {
        let target = OwnedTexture::new(
            &gfx,
            TextureDesc {
                format: alchemii_gfx::Format::Bgra8,
                ..TextureDesc::new(width, height, Roles::TARGET)
            },
        );
        for (name, filter, sharpness) in [
            ("nearest", Filter::Nearest, 0.5),
            ("bilinear", Filter::Bilinear, 0.5),
            ("sharp-bilinear", Filter::SharpBilinear, 0.5),
            ("browser-spatial", Filter::Spatial, 0.0),
            ("browser-spatial", Filter::Spatial, 1.0),
            ("spatial", Filter::Spatial, 0.0),
            ("spatial", Filter::Spatial, 1.0),
        ] {
            if only.as_ref().is_some_and(|only| only != name) {
                continue;
            }
            let mut presenter = Presenter::new(&gfx);
            presenter.use_browser_spatial(name == "browser-spatial");
            presenter.set_filter(Options {
                filter,
                sharpness,
                ..Options::default()
            });
            let mut ms = Vec::with_capacity(600);
            for i in 0..664 {
                let before = render_engine_ns();
                let serial = presenter.present_display_in(
                    &source,
                    target.id,
                    target.format(),
                    [0.0, 0.0, width as f32, height as f32],
                );
                gfx.wait(serial);
                let duration = render_engine_ns() - before;
                if i >= 64 {
                    ms.push(duration as f64 / 1e6);
                }
            }
            ms.sort_by(f64::total_cmp);
            println!(
                "Vulkan {width}x{height} {name} {sharpness}: p50 {:.3} ms, p95 {:.3} ms, max {:.3} ms",
                ms[299], ms[569], ms[599]
            );
            if name == "spatial" && height == 1080 {
                spatial_1080p = ms[569];
            }
        }
    }
    let v3d = gfx.device().name().contains("V3D");
    assert!(
        !v3d || spatial_1080p <= 3.0,
        "1080p p95 exceeds the spec's V3DV budget"
    );
}
