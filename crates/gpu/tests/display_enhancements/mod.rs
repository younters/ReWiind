use super::*;
use gpu_test::wait;
use alchemii_gpu::PresentationOptions;
use alchemii_render::{Draw, Image};
use std::sync::{Arc, Mutex};

fn adapter() -> Option<gpu_test::Gfx> {
    gpu_test::gfx()
}

fn window_rgb(gpu: &mut Renderer, picture: &Picture) -> Vec<[u8; 3]> {
    window_rgba(gpu, picture)
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[r, g, b, _]| [r, g, b])
        .collect()
}

fn clear(gpu: &mut Renderer, rect: Rect, rgb: [u8; 3], depth: Option<u32>) {
    gpu.push(Command::Clear(Clear {
        rect,
        colour: [rgb[0], rgb[1], rgb[2], 255],
        colour_mask: true,
        alpha_mask: true,
        depth,
        format: 0,
    }));
}

const RECT: Rect = Rect {
    x: 0,
    y: 0,
    width: 32,
    height: 8,
};
const SIZE: [u32; 2] = [RECT.width, RECT.height];

fn colour_draw(state: State, positions: [[f32; 3]; 3], rgb: [i32; 3]) -> Draw {
    Draw {
        state,
        primitive: Primitive::Triangles,
        vertices: positions
            .map(|position| Vertex {
                position,
                ..Default::default()
            })
            .into(),
        colours: [[rgb[0], rgb[1], rgb[2], 255], [0; 4], [0; 4], [0; 4]],
        constants: [[0; 4]; 4],
        copy_dependencies: Vec::new(),
        images: [const { None }; 8],
    }
}

#[test]
fn multisample_intersections_depth_and_copy_isolation() {
    let Some(gfx) = adapter() else {
        eprintln!("Display fixture skipped: no GPU device");
        return;
    };
    for scale in [1, 3] {
        let options = Options {
            scale,
            efb_readbacks: false,
        };
        let mut ordinary = Renderer::new(gfx.clone(), options).unwrap();
        let mut enhanced = Renderer::new(gfx.clone(), options).unwrap();
        let reports = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&reports);
        enhanced.set_diagnostic(move |message| sink.lock().unwrap().push(message.to_owned()));
        // Without the optional adapter feature, the portable device supports 4 but not 8.
        wait(enhanced.configure_presentation(PresentationOptions {
            msaa: 8,
            ..Default::default()
        }))
        .unwrap();
        assert_eq!(enhanced.presentation_statistics().samples, 4);
        assert_eq!(
            reports.lock().unwrap().as_slice(),
            ["graphics: MSAA reduced to 4 (requested 8)"]
        );

        let zstate = |write| {
            scene_state(
                32,
                8,
                &[
                    (0x28, 0),
                    (0xc0, 0x8_fff0),
                    (0xc1, 0x8_ff80),
                    (0x40, 3 | if write { 16 } else { 0 }),
                ],
            )
        };
        let state = zstate(true);
        let far = colour_draw(
            state.clone(),
            [[0., 0., -0.5], [32., 0., -0.5], [31., 8., -0.5]],
            [0, 0, 255],
        );
        let near = colour_draw(
            zstate(false),
            [[0., 8., -0.75], [32., 8., -0.75], [0., 0., -0.75]],
            [255, 0, 0],
        );
        let middle = colour_draw(
            state.clone(),
            [[2., 5., -0.625], [8., 5., -0.625], [2., 8., -0.625]],
            [0, 255, 0],
        );
        let observe = |gpu: &mut Renderer| {
            clear(gpu, RECT, [0, 0, 0], Some(0xffffff));
            for draw in [&far, &near, &middle] {
                gpu.draw(draw);
            }
            let rect = Rect {
                x: 3,
                y: 3,
                width: 4,
                height: 4,
            };
            // Both CPU pokes must be reflected in both images in guest order.
            for (address, value) in [
                (3 << 2 | 3 << 12, 0xff112233),
                (1 << 22 | 3 << 2 | 3 << 12, 0x123456),
            ] {
                gpu.push(Command::Write {
                    state: Box::new(state.clone()),
                    pe: [15 | 16, 24, 0, 0, 2],
                    address,
                    value,
                });
            }
            let snapshot = gpu.read_efb_wait().unwrap();
            let pe = [0, 0, 0, 0, 2];
            assert_eq!(
                snapshot.read(&state, &pe, 3 << 2 | 3 << 12) & 0xff_ffff,
                0x112233
            );
            assert_eq!(
                snapshot.read(&state, &pe, 1 << 22 | 3 << 2 | 3 << 12),
                0x123456
            );
            let copies = [0, 3].map(|format| {
                let copy_state = scene_state(32, 8, &[(0x43, format)]);
                let range = Range {
                    address: 0x4000 + 64 * format,
                    bytes: 64,
                    generation: 2,
                };
                gpu.push(Command::Copy(Box::new(Copy {
                    pending_ram: false,
                    state: copy_state,
                    control: 6 << 4,
                    rect,
                    destination: range.address,
                    stride: 64,
                    range: Some(range),
                })));
                gpu.read_copy_wait(range).unwrap().rgba
            });
            let pic = picture(gpu, &state, SIZE);
            let window = window_rgb(gpu, &pic);
            let capture = gpu.capture(pic).unwrap();
            // The second field reads every other row of the live display copy.
            let field = |generation| Present {
                frame: Frame {
                    even: true,
                    interlaced: true,
                    number: 2,
                    time: 42,
                    field_cycles: 17,
                    width: 32,
                    height: 4,
                    rgb: Vec::new(),
                },
                range: Some(Range {
                    address: 0x8040,
                    bytes: 7 * 64,
                    generation,
                }),
                stride: 128,
                yuyv: Some([235, 128, 235, 128].repeat(7 * 16)),
                bands: Vec::new(),
            };
            let pic = gpu.push(Command::Present(field(1))).unwrap();
            assert_eq!(
                pic.has_enhanced_image(),
                gpu.presentation_statistics().samples > 1
            );
            let field_window = window_rgb(gpu, &pic);
            let row = (32 * scale) as usize;
            for line in 0..(4 * scale) as usize {
                let from =
                    ((line / scale as usize) * 2 + 1) * scale as usize + line % scale as usize;
                assert_eq!(
                    &field_window[line * row..(line + 1) * row],
                    &window[from * row..(from + 1) * row]
                );
            }
            let field = gpu.capture(pic).unwrap();
            let hacked = Present {
                frame: Frame {
                    number: 3,
                    ..field.clone()
                },
                range: Some(Range {
                    address: 0x8040,
                    bytes: 7 * 64,
                    generation: 3,
                }),
                stride: 128,
                yuyv: None,
                bands: Vec::new(),
            };
            // Supply CPU-authored RGB at the unscaled guest width and height.
            let mut hacked = hacked;
            hacked.frame.width = 32;
            hacked.frame.height = 4;
            hacked.frame.rgb = vec![255; 32 * 4 * 3];
            let pic = gpu.push(Command::Present(hacked)).unwrap();
            assert!(!pic.has_enhanced_image());
            assert_eq!(window_rgb(gpu, &pic), vec![[255; 3]; 32 * 4]);
            (capture.rgb, copies, field.rgb, window)
        };
        let (reference, ref_copies, ref_field, _) = observe(&mut ordinary);
        let (actual, copies, field, window) = observe(&mut enhanced);
        assert_eq!(copies, ref_copies);
        assert_eq!(field, ref_field);
        assert_eq!(actual, reference);
        assert!(window.iter().any(|&[r, _, b]| r > 0 && b > 0));
        for (x, y, expected) in [
            (20, 1, [0, 0, 255]),
            (0, 7, [255, 0, 0]),
            (2, 6, [0, 255, 0]),
        ] {
            let at = (y * 32 * scale * scale + x * scale) as usize;
            assert_eq!(window[at], expected, "{x},{y} at scale {scale}");
        }
        let depth_display = scene_state(32, 8, &[(0x43, 3)]);
        for _ in 0..2 {
            let pic = picture(&mut enhanced, &depth_display, SIZE);
            assert!(
                !pic.has_enhanced_image(),
                "a new Z24 copy supersedes the earlier MSAA colour copy"
            );
        }
        assert_eq!(
            reports.lock().unwrap().as_slice(),
            [
                "graphics: MSAA reduced to 4 (requested 8)",
                "graphics: MSAA reduced to 1 (picture requires single-sample pixel operations)",
            ]
        );
        assert!(ordinary.presentation_statistics().image.is_none());
        assert_eq!(
            enhanced.presentation_statistics().image.unwrap().draws,
            enhanced.statistics().draws
        );
        assert!(
            enhanced.presentation_statistics().image_bytes
                > ordinary.presentation_statistics().image_bytes
        );
    }
}

#[test]
fn anisotropy_integrates_only_minified_direct_linear_colour() {
    let Some(gfx) = adapter() else {
        eprintln!("Filtering fixture skipped: no GPU device");
        return;
    };
    // Eight-texel stripes with equal dark/light area yield 127.5 across a
    // complete period, regardless of phase.
    let stripes = Arc::new(Image {
        id: 1,
        size: [64, 8],
        format: 1,
        source: None,
        palette: None,
        levels: vec![[0, 0, 0, 0, 255, 255, 255, 255].repeat(64)].into(),
        key_mip: None,
        key_unavailable: false,
        retained_mips: None,
    });
    for scale in [1, 3] {
        let mut gpu = Renderer::new(
            gfx.clone(),
            Options {
                scale,
                efb_readbacks: false,
            },
        )
        .unwrap();
        wait(gpu.configure_presentation(PresentationOptions {
            anisotropy: 16,
            ..Default::default()
        }))
        .unwrap();
        for (min, magnified, z_texture, indirect_only) in [
            (4, false, false, false),
            (5, false, false, false),
            (6, false, false, false),
            (0, false, false, false),
            (1, false, false, false),
            (2, false, false, false),
            (3, false, false, false),
            (7, false, false, false),
            (4, true, false, false),
            (4, false, true, false),
            (4, false, false, true),
        ] {
            // Use PE bump alpha as the colour source for the indirect-only control.
            let indirect = if indirect_only {
                vec![
                    (0, 1 << 16),
                    (0x10, 1 << 7),
                    (0x28, 5 << 7),
                    (0xc0, 0x8_fffa),
                ]
            } else {
                Vec::new()
            };
            let mut bp = vec![
                (0x30, 63),
                (0x31, 7),
                (0x80, min << 5 | 1 | 3 << 19),
                (0x84, 0x4000),
                (0xf5, if z_texture { 2 << 2 } else { 0 }),
            ];
            bp.extend(indirect);
            if z_texture {
                // The final lookup supplies Z alone. The direct colour value is constant.
                bp.extend([(0xc0, 0x8_fff0), (0xc1, 0x8_ff80), (0x40, 0x1f), (0x41, 0)]);
                clear(&mut gpu, RECT, [0; 3], Some(0xffffff));
            }
            let state = scene_state(32, 8, &bp);
            let mut vertices = quad(0., 0., 32., 8.);
            for vertex in &mut vertices {
                vertex.textures[0][0] *= if magnified { 0.125 } else { 4.0 };
                vertex.textures[0][0] += 2.0 / 64.0;
            }
            gpu.draw(&Draw {
                state: state.clone(),
                primitive: Primitive::Quads,
                vertices,
                colours: [[0; 4]; 4],
                constants: [[0; 4]; 4],
                copy_dependencies: Vec::new(),
                images: std::array::from_fn(|i| (i == 0).then(|| Arc::clone(&stripes))),
            });
            if z_texture {
                // Compare against a depth between the stripe average and the bright stripe.
                let z_test = scene_state(
                    32,
                    8,
                    &[(0x28, 0), (0xc0, 0x8_fff0), (0xc1, 0x8_ff80), (0x40, 3)],
                );
                let mut vertices = quad(0., 0., 32., 8.);
                for vertex in &mut vertices {
                    vertex.position[2] = 180.0 / 16_777_200.0 - 1.0;
                }
                gpu.draw(&Draw {
                    state: z_test,
                    primitive: Primitive::Quads,
                    vertices,
                    colours: [[255; 4], [0; 4], [0; 4], [0; 4]],
                    constants: [[0; 4]; 4],
                    copy_dependencies: Vec::new(),
                    images: [const { None }; 8],
                });
            }
            let pic = picture(&mut gpu, &state, SIZE);
            assert!(pic.has_enhanced_image());
            let window = window_rgb(&mut gpu, &pic);
            let guest = gpu.capture(pic).unwrap();
            let guest = guest.rgb.as_chunks::<3>().0;
            let error = |rgb: &[[u8; 3]]| {
                let row = (32 * scale) as usize;
                rgb[2 * row..6 * row]
                    .iter()
                    .map(|p| p[0].abs_diff(128) as u32)
                    .sum::<u32>()
            };
            if matches!(min, 4..=6) && !magnified && !z_texture && !indirect_only {
                assert!(
                    error(&window) < error(guest),
                    "mode {min}, scale {scale}: {} vs {}",
                    error(&window),
                    error(guest)
                );
            } else {
                assert_eq!(
                    window, guest,
                    "mode {min}, magnified {magnified}, Z {z_texture}, indirect {indirect_only}"
                );
            }
        }
    }
}

mod widescreen;
