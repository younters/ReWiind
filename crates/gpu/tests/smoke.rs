#![cfg_attr(test, allow(clippy::unwrap_used))]

#[path = "support/mod.rs"]
mod gpu_test;

use alchemii_gfx::{Backend, Format, Roles, TextureDesc};
use alchemii_gpu::{Options, OwnedTexture};
use alchemii_gx::{Decoder, Memory, Primitive, Sink, State, Vertex};
use alchemii_render::{Band, Clear, Command, Copy, Frame, Present, Range, Rect};

type Renderer = alchemii_gpu::Renderer<gpu_test::Gfx>;
type Picture = alchemii_gpu::Picture<gpu_test::Gfx>;

/// Presents `picture` into a new RGBA8 target of its window size and reads it back.
fn window_rgba(gpu: &mut Renderer, picture: &Picture) -> Vec<u8> {
    let size = picture.window_size();
    let target = OwnedTexture::new(
        gpu.backend(),
        TextureDesc::new(size[0], size[1], Roles::TARGET | Roles::COPY_SOURCE),
    );
    gpu.present_to(picture, &target);
    gpu_test::read_texture(gpu.backend(), target.id, size)
}

fn gpu(scale: u32) -> Option<Renderer> {
    let gfx = gpu_test::gfx()?;
    Some(
        Renderer::new(
            gfx,
            Options {
                scale,
                efb_readbacks: true,
            },
        )
        .unwrap(),
    )
}

pub fn state(cp: &[(u8, u32)], xf: &[(u16, u32)], bp: &[(u8, u32)]) -> State {
    struct Null;
    impl Memory for Null {
        fn read(&self, _: u32, out: &mut [u8]) -> bool {
            out.fill(0);
            false
        }
    }
    impl Sink for Null {
        fn draw(&mut self, _: &State, _: Primitive, _: &[Vertex]) {}
        fn bp_write(&mut self, _: &State, _: u8, _: u32) {}
        fn display_list(&mut self, _: u32, _: u32) {}
        fn problem(&mut self, issue: alchemii_gx::Problem) {
            panic!("{issue:?}");
        }
    }
    let mut data = Vec::new();
    for &(register, value) in cp {
        data.extend([8, register]);
        data.extend(value.to_be_bytes());
    }
    for &(register, value) in xf {
        data.extend([0x10, 0, 0]);
        data.extend(register.to_be_bytes());
        data.extend(value.to_be_bytes());
    }
    for &(register, value) in bp {
        let [_, a, b, c] = value.to_be_bytes();
        data.extend([0x61, register, a, b, c]);
    }
    let mut decoder = Decoder::new();
    decoder.feed(&data, &Null, &mut Null);
    decoder.state().clone()
}

#[test]
fn draws_and_clears_then_reads_back_a_scaled_frame() {
    let Some(mut gpu) = gpu(2) else {
        println!("GPU smoke test skipped: no GPU device");
        return;
    };
    let rect = Rect {
        x: 0,
        y: 0,
        width: 16,
        height: 4,
    };
    gpu.push(Command::Clear(Clear {
        rect,
        colour: [13, 24, 35, 255],
        colour_mask: true,
        alpha_mask: true,
        depth: Some(0x335500),
        format: 0,
    }));
    let copy_state = state(&[], &[], &[(0x53, (32 << 12) | (32 << 18))]);
    let range = Range {
        address: 0x4000,
        bytes: 16 * 4 * 2,
        generation: 1,
    };
    gpu.push(Command::Copy(Box::new(Copy {
        pending_ram: false,
        state: copy_state.clone(),
        control: 1 << 14,
        rect,
        destination: range.address,
        stride: 32,
        range: Some(range),
    })));
    let present = |range, yuyv: Option<Vec<u8>>| {
        Command::Present(Present {
            frame: Frame {
                number: 0,
                time: 0,
                field_cycles: 0,
                width: 16,
                height: 4,
                even: false,
                interlaced: false,
                rgb: if yuyv.is_some() {
                    Vec::new()
                } else {
                    [1, 2, 3].repeat(64)
                },
            },
            range: Some(range),
            stride: 32,
            yuyv,
            bands: Vec::new(),
        })
    };
    let yuyv = [16, 128, 235, 128].repeat(32);
    let pic = gpu.push(present(range, Some(yuyv.clone()))).unwrap();
    assert!(
        pic.frame.rgb.is_empty(),
        "the retained copy skips CPU conversion"
    );
    assert_eq!(pic.size(), [32, 8]);
    let frame = gpu.capture(pic).unwrap();
    assert_eq!(frame.rgb, [13, 24, 35].repeat(32 * 8));
    let snapshot = gpu.take_readback().unwrap();
    assert_eq!(
        snapshot.read(&copy_state, &[0, 0, 0, 0, 2], 0x0840_0000),
        0x335500
    );

    let newer = Range {
        generation: 2,
        ..range
    };
    let pic = gpu.push(present(newer, None)).unwrap();
    assert_eq!(gpu.capture(pic).unwrap().rgb, [1, 2, 3].repeat(64));
    let mut bytes = Vec::new();
    alchemii_render::stream::Writer::new(&mut bytes)
        .unwrap()
        .push(&mut present(newer, Some(yuyv)))
        .unwrap();
    let replayed = alchemii_render::stream::Reader::new(bytes.as_slice())
        .unwrap()
        .read()
        .unwrap()
        .unwrap();
    let pic = gpu.push(replayed).unwrap();
    assert_eq!(
        gpu.capture(pic).unwrap().rgb,
        [0, 0, 0, 255, 255, 255].repeat(32)
    );
}

fn scene_state(width: u32, height: u32, bp: &[(u8, u32)]) -> State {
    scene_state_with_xf(width, height, bp, &[], 1 << 9)
}

fn scene_state_with_xf(
    width: u32,
    height: u32,
    bp: &[(u8, u32)],
    extra_xf: &[(u16, u32)],
    vcd: u32,
) -> State {
    let (w, h) = (width as f32, height as f32);
    let mut xf: Vec<_> = [1_f32, 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.]
        .into_iter()
        .enumerate()
        .map(|(i, x)| (i as u16, x.to_bits()))
        .collect();
    xf.extend(
        [w / 2., h / 2., 16_777_200., w / 2., h / 2., 16_777_200.]
            .into_iter()
            .enumerate()
            .map(|(i, x)| (0x101a + i as u16, x.to_bits())),
    );
    xf.extend(
        [2. / w, -1., 2. / h, -1., 1., 0., f32::from_bits(1)]
            .into_iter()
            .enumerate()
            .map(|(i, x)| (0x1020 + i as u16, x.to_bits())),
    );
    xf.extend([(0x103f, 1), (0x1040, 5 << 7)]);
    xf.extend_from_slice(extra_xf);
    let mut registers = vec![
        (0x21, ((width - 1) << 12) | (height - 1)),
        (0x41, 8 | 16),
        (0xf3, 0x3f0000),
        (0xf6, 4),
        (0xf7, 14),
        (0x53, (32 << 12) | (32 << 18)),
        (0x28, 64),
        (0xc0, 0x8fff8),
        (0xc1, 0x8ffc0),
    ];
    registers.extend_from_slice(bp);
    state(
        &[(0x50, vcd), (0x60, 1), (0x70, 9 | (9 << 21))],
        &xf,
        &registers,
    )
}

fn quad(x: f32, y: f32, w: f32, h: f32) -> Vec<Vertex> {
    [
        ([x, y, -0.5], [0., 0.]),
        ([x + w, y, -0.5], [1., 0.]),
        ([x + w, y + h, -0.5], [1., 1.]),
        ([x, y + h, -0.5], [0., 1.]),
    ]
    .into_iter()
    .map(|(position, uv)| {
        let mut vertex = Vertex {
            position,
            ..Default::default()
        };
        vertex.textures[0] = uv;
        vertex
    })
    .collect()
}

fn picture(gpu: &mut Renderer, state: &State, size: [u32; 2]) -> Picture {
    let [w, h] = size;
    let stride = w * 2;
    let range = Range {
        address: 0x8000,
        bytes: (stride * h) as usize,
        generation: 1,
    };
    gpu.push(Command::Copy(Box::new(Copy {
        pending_ram: false,
        state: state.clone(),
        control: 1 << 14,
        rect: Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        },
        destination: range.address,
        stride,
        range: Some(range),
    })));
    gpu.push(Command::Present(Present {
        frame: Frame {
            number: 0,
            time: 0,
            field_cycles: 0,
            width: w as usize,
            height: h as usize,
            even: false,
            interlaced: false,
            rgb: vec![0; (w * h * 3) as usize],
        },
        range: Some(range),
        stride,
        yuyv: None,
        bands: Vec::new(),
    }))
    .unwrap()
}

#[test]
fn draws_from_retained_texture_and_from_rewritten_ram() {
    use alchemii_render::{Draw, Image};
    use std::sync::Arc;

    let Some(mut gpu) = gpu(1) else {
        println!("Texture copy GPU test skipped: no GPU device");
        return;
    };
    let state = scene_state(24, 4, &[]);
    let range = Range {
        address: 0x4000,
        bytes: 32,
        generation: 1,
    };
    let rect = Rect {
        x: 0,
        y: 0,
        width: 8,
        height: 4,
    };
    gpu.push(Command::Clear(Clear {
        rect,
        colour: [99; 4],
        colour_mask: true,
        alpha_mask: true,
        depth: None,
        format: 1,
    }));
    gpu.push(Command::Copy(Box::new(Copy {
        pending_ram: false,
        state: state.clone(),
        control: 1 << 4,
        rect,
        destination: range.address,
        stride: 32,
        range: Some(range),
    })));
    let draw = |x, id, source, bytes| Draw {
        state: state.clone(),
        primitive: Primitive::Quads,
        vertices: quad(x, 0., 8., 4.),
        colours: [[0; 4]; 4],
        constants: [[0; 4]; 4],
        copy_dependencies: Vec::new(),
        images: std::array::from_fn(|i| {
            (i == 0).then(|| {
                Arc::new(Image {
                    key_mip: None,
                    key_unavailable: false,
                    retained_mips: None,
                    id,
                    size: [8, 4],
                    format: 1,
                    source: Some(source),
                    levels: vec![vec![bytes; 32]].into(),
                    palette: None,
                })
            })
        }),
    };
    gpu.draw(&draw(
        0.,
        1,
        Range {
            generation: 0,
            ..range
        },
        0,
    ));
    gpu.draw(&draw(8., 2, range, 0));
    gpu.draw(&draw(
        16.,
        3,
        Range {
            generation: 2,
            ..range
        },
        191,
    ));
    gpu.request_copy(range);
    let pic = picture(&mut gpu, &state, [24, 4]);
    let frame = gpu.capture(pic).unwrap();
    for row in frame.rgb.as_chunks::<72>().0 {
        assert_eq!(&row[..24], &[0; 24]);
        assert_eq!(&row[24..48], &[99; 24]);
        assert_eq!(&row[48..], &[191; 24]);
    }
    let [(returned, pixels)] = gpu.take_copies().try_into().ok().unwrap();
    assert_eq!(range, returned);
    assert_eq!(pixels.size, [8, 4]);
    assert_eq!(pixels.rgba, [99; 128]);
}

#[test]
fn samples_retained_mips_at_guest_resolution() {
    use alchemii_render::{Draw, Image};
    use std::sync::Arc;
    for scale in [1, 2] {
        let Some(mut gpu) = gpu(scale) else {
            println!("Mip copy test skipped: no GPU device");
            return;
        };
        let state = scene_state(24, 8, &[(0x53, (32 << 12) | (32 << 18))]);
        let mut ranges = Vec::new();
        for (side, address, colour) in
            [(8, 0x4000, [255, 0, 0, 255]), (4, 0x4080, [0, 255, 0, 255])]
        {
            let rect = Rect {
                x: 0,
                y: 0,
                width: side,
                height: side,
            };
            gpu.push(Command::Clear(Clear {
                rect,
                colour,
                colour_mask: true,
                alpha_mask: true,
                depth: None,
                format: 0,
            }));
            let range = Range {
                address,
                bytes: (side * side * 2) as usize,
                generation: 9 - side as u64,
            };
            ranges.push(range);
            gpu.push(Command::Copy(Box::new(Copy {
                pending_ram: true,
                state: state.clone(),
                control: 5 << 4,
                rect,
                destination: address,
                stride: side * 8,
                range: Some(range),
            })));
        }
        let image = Arc::new(Image {
            key_mip: None,
            key_unavailable: false,
            id: 1,
            size: [8, 8],
            format: 5,
            source: Some(ranges[0]),
            retained_mips: Some(ranges.into_boxed_slice()),
            levels: vec![vec![0; 128], vec![0; 32]].into(),
            palette: None,
        });
        for (x, lod) in [(8., 0), (16., 16)] {
            gpu.draw(&Draw {
                state: scene_state(24, 8, &[(0x80, 1 << 5), (0x84, lod | (lod << 8))]),
                primitive: Primitive::Quads,
                vertices: quad(x, 0., 8., 8.),
                colours: [[0; 4]; 4],
                constants: [[0; 4]; 4],
                copy_dependencies: Vec::new(),
                images: std::array::from_fn(|i| (i == 0).then(|| image.clone())),
            });
        }
        let pic = picture(&mut gpu, &state, [24, 8]);
        let frame = gpu.capture(pic).unwrap();
        for (x, channel) in [(12, 0), (20, 1)] {
            let at = (4 * scale * 24 + x) as usize * scale as usize * 3;
            assert!(
                frame.rgb[at + channel] > frame.rgb[at + 1 - channel],
                "scale {scale}, x {x}: {:?}",
                &frame.rgb[at..at + 3]
            );
        }
    }
}

#[test]
fn samples_cropped_ia8_and_rgba8_copies_at_guest_resolution() {
    use alchemii_render::{Draw, Image};
    use std::sync::Arc;

    for (format, tile_bytes) in [(3, 32), (6, 64)] {
        for scale in [1, 2] {
            let Some(mut gpu) = gpu(scale) else {
                println!("Cropped copy test skipped: no GPU device");
                return;
            };
            let state = scene_state(24, 6, &[(0x53, (32 << 12) | (32 << 18))]);
            let rect = Rect {
                x: 0,
                y: 0,
                width: 8,
                height: 6,
            };
            for y in 0..rect.height {
                gpu.push(Command::Clear(Clear {
                    rect: Rect {
                        y,
                        height: 1,
                        ..rect
                    },
                    colour: [10 + 13 * y as u8, 21, 35, 255],
                    colour_mask: true,
                    alpha_mask: true,
                    depth: None,
                    format: 0,
                }));
            }
            let range = Range {
                address: 0x4000,
                bytes: 4 * tile_bytes,
                generation: 1,
            };
            gpu.push(Command::Copy(Box::new(Copy {
                pending_ram: true,
                state: state.clone(),
                control: format << 4,
                rect,
                destination: range.address,
                stride: 2 * tile_bytes as u32,
                range: Some(range),
            })));
            let pixels = gpu.read_copy_wait(range).unwrap();
            let mut tiled = vec![0; range.bytes];
            for tile_y in 0..2 {
                for tile_x in 0..2 {
                    let base = (tile_y * 2 + tile_x) * tile_bytes;
                    for y in 0..4 {
                        for x in 0..4 {
                            let i = ((tile_y * 4 + y).min(5) * 8 + tile_x * 4 + x) * 4;
                            let [r, g, b, a] = pixels.rgba[i..i + 4].try_into().unwrap();
                            let at = base + (y * 4 + x) * 2;
                            tiled[at..at + 2].copy_from_slice(&[a, r]);
                            if format == 6 {
                                tiled[at + 32..at + 34].copy_from_slice(&[g, b]);
                            }
                        }
                    }
                }
            }
            let draw = |x, id, source, level: Vec<u8>| Draw {
                state: state.clone(),
                primitive: Primitive::Quads,
                vertices: quad(x, 0., 8., 5.),
                colours: [[0; 4]; 4],
                constants: [[0; 4]; 4],
                copy_dependencies: Vec::new(),
                images: std::array::from_fn(|i| {
                    (i == 0).then(|| {
                        Arc::new(Image {
                            key_mip: None,
                            key_unavailable: false,
                            retained_mips: None,
                            id,
                            size: [8, 5],
                            format,
                            source,
                            levels: vec![level.clone()].into(),
                            palette: None,
                        })
                    })
                }),
            };
            gpu.draw(&draw(8., 1, Some(range), vec![0; range.bytes]));
            gpu.draw(&draw(16., 2, None, tiled));
            let pic = picture(&mut gpu, &state, [24, 6]);
            let frame = gpu.capture(pic).unwrap();
            let segment = 8 * scale as usize * 3;
            for row in frame.rgb.chunks_exact(3 * segment).take(5 * scale as usize) {
                assert_eq!(&row[segment..2 * segment], &row[2 * segment..]);
                assert!(row[2 * segment..].iter().any(|&byte| byte != 0));
            }
        }
    }
}

/// Depth format 11 puts the top byte in the intensity and the middle byte in the alpha: format 3
/// with its bytes swapped.
#[test]
fn a_swapped_depth_copy_holds_the_top_byte_as_intensity() {
    for scale in [1, 2] {
        let Some(mut gpu) = gpu(scale) else {
            println!("Depth copy test skipped: no GPU device");
            return;
        };
        let state = scene_state(8, 4, &[(0x43, 3), (0x53, (32 << 12) | (32 << 18))]);
        let rect = Rect {
            x: 0,
            y: 0,
            width: 8,
            height: 4,
        };
        gpu.push(Command::Clear(Clear {
            rect,
            colour: [0; 4],
            colour_mask: true,
            alpha_mask: true,
            depth: Some(0xab_cd_ef),
            format: 3,
        }));
        for (format, texel) in [
            (3, [0xcd, 0xcd, 0xcd, 0xab]),
            (11, [0xab, 0xab, 0xab, 0xcd]),
        ] {
            let range = Range {
                address: 0x4000 + format * 0x1000,
                bytes: 64,
                generation: 1,
            };
            gpu.push(Command::Copy(Box::new(Copy {
                pending_ram: true,
                state: state.clone(),
                control: ((format & 7) << 4) | (format & 8),
                rect,
                destination: range.address,
                stride: 64,
                range: Some(range),
            })));
            let pixels = gpu.read_copy_wait(range).unwrap();
            assert_eq!(
                pixels.rgba,
                texel.repeat(32),
                "format {format}, scale {scale}"
            );
        }
    }
}

#[test]
#[ignore = "release GPU throughput measurement"]
fn heavy_scene() {
    use alchemii_render::{Draw, Image};
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    const DRAWS: usize = 2000;
    const FRAMES: usize = 20;
    let textures: Vec<_> = (0..100)
        .map(|i| {
            Arc::new(Image {
                key_mip: None,
                key_unavailable: false,
                retained_mips: None,
                id: i + 1,
                size: [16, 16],
                format: 1,
                source: None,
                levels: vec![(0..256).map(|value| (i * 37 + value * 7) as u8).collect()].into(),
                palette: None,
            })
        })
        .collect();
    let states: Vec<_> = (0..60)
        .map(|i| {
            scene_state(
                640,
                480,
                &[
                    (0x30, 15),
                    (0x31, 15),
                    (0xc0, 0x8_f800 | (i % 15) << 4 | (i / 15)),
                ],
            )
        })
        .collect();
    let scene: Vec<_> = (0..DRAWS)
        .map(|i| {
            let [x, y] = [(i % 50) as f32 * 12.8, (i / 50) as f32 * 12.];
            Draw {
                state: states[i % states.len()].clone(),
                primitive: Primitive::Quads,
                vertices: quad(x, y, 12.8, 12.),
                colours: [[i as i32 & 255; 4]; 4],
                constants: [[0; 4]; 4],
                copy_dependencies: Vec::new(),
                images: std::array::from_fn(|j| {
                    (j == 0).then(|| Arc::clone(&textures[i % textures.len()]))
                }),
            }
        })
        .collect();
    // Measure backend time after decoding the recorded commands. Replay uses
    // these same packets, with disk I/O and decoding timed separately by the caller.
    let mut recording = Vec::new();
    {
        use alchemii_render::stream::Writer;
        let mut writer = Writer::new(&mut recording).unwrap();
        for draw in scene {
            writer.push(&mut Command::Draw(Box::new(draw))).unwrap();
        }
        writer.flush().unwrap();
    }
    let mut reader =
        alchemii_render::stream::Reader::new(std::io::Cursor::new(&recording)).unwrap();
    let mut scene = Vec::new();
    while let Some(Command::Draw(draw)) = reader.read().unwrap() {
        scene.push(draw);
    }
    assert_eq!(scene.len(), DRAWS);
    for scale in [1, 2] {
        let Some(mut gpu) = gpu(scale) else {
            println!("Heavy scene skipped: no GPU device");
            return;
        };
        let clock = Instant::now();
        gpu.set_clock(move || clock.elapsed());
        let mut timings = Vec::new();
        for frame_index in 0..FRAMES {
            let start = Instant::now();
            for draw in &scene {
                gpu.draw(draw);
            }
            let pic = picture(&mut gpu, &states[0], [640, 480]);
            gpu.backend()
                .wait(gpu.backend().submit(&alchemii_gfx::List::new()));
            timings.push(start.elapsed());
            if frame_index + 1 == FRAMES
                && let Some(directory) = std::env::var_os("ALCHEMII_HEAVY_SCENE_CAPTURE_DIR")
            {
                let path = std::path::PathBuf::from(directory).join(format!("scale-{scale}.rgb"));
                std::fs::write(path, gpu.capture(pic).unwrap().rgb).unwrap();
            }
        }
        let stats = gpu.statistics();
        assert_eq!(stats.draws, (DRAWS * FRAMES) as u64);
        assert_eq!(stats.shaders, 60);
        let ms = |time: Duration| time.as_secs_f64() * 1e3;
        let warm = &mut timings[1..];
        let mean = ms(warm.iter().sum::<Duration>()) / warm.len() as f64;
        warm.sort_unstable();
        let p95 = ms(warm[(warm.len() * 95 / 100).min(warm.len() - 1)]);
        println!(
            "Scale {scale}: {DRAWS} draws/frame, 100 textures, {} shaders, {} pipelines, warm mean {mean:.3} ms, p95 {p95:.3} ms, cold {:.3} ms, longest compile {:.3} ms",
            stats.shaders,
            stats.pipelines,
            ms(timings[0]),
            ms(stats.longest_compile)
        );
    }
}

#[test]
fn early_depth_updates_survive_alpha_rejection() {
    use alchemii_render::Draw;

    let Some(mut gpu) = gpu(1) else {
        println!("Depth test skipped: no GPU device");
        return;
    };
    let rect = Rect {
        x: 0,
        y: 0,
        width: 16,
        height: 4,
    };
    gpu.push(Command::Clear(Clear {
        rect,
        colour: [0, 0, 0, 255],
        colour_mask: true,
        alpha_mask: true,
        depth: Some(0xffffff),
        format: 0,
    }));
    let draw = |x: f32, z: f32, width: u32, early: bool, pass: bool| {
        let mut vertices = quad(x, 0., width as f32, 4.);
        for vertex in &mut vertices {
            vertex.position[2] = z;
        }
        Draw {
            state: scene_state(
                16,
                4,
                &[
                    (0x28, 0),
                    (0xc0, 0x8_fff0),
                    (0xc1, 0x8_ff80),
                    (0x43, if early { 64 } else { 0 }),
                    (0x40, 0x13),
                    (0xf3, if pass { 0x3f0000 } else { 0 }),
                ],
            ),
            primitive: Primitive::Quads,
            vertices,
            colours: [[227, 52, 128, 255], [0; 4], [0; 4], [0; 4]],
            constants: [[0; 4]; 4],
            copy_dependencies: Vec::new(),
            images: [const { None }; 8],
        }
    };
    let mut triangle_list = draw(0., -0.75, 8, true, false);
    triangle_list.primitive = Primitive::Triangles;
    triangle_list.vertices = [0, 1, 2, 0, 2, 3].map(|i| triangle_list.vertices[i]).into();
    gpu.draw(&triangle_list);
    gpu.draw(&draw(8., -0.75, 8, false, false));
    let visible = draw(0., -0.5, 16, false, true);
    gpu.draw(&visible);
    let pic = picture(&mut gpu, &visible.state, [16, 4]);
    let mut desc = TextureDesc::new(32, 8, Roles::TARGET);
    desc.format = Format::Bgra8;
    let surface_target = OwnedTexture::new(gpu.backend(), desc);
    gpu.present_to(&pic, &surface_target);
    let frame = gpu.capture(pic).unwrap();
    for row in frame.rgb.as_chunks::<48>().0 {
        assert_eq!(&row[..24], &[0; 24]);
        assert_eq!(&row[24..], [227, 52, 128].repeat(8));
    }
    let snapshot = gpu.take_readback().unwrap();
    let expected = |z: f32| (16_777_200. * (z + 1.)).round() as u32;
    assert!(
        snapshot
            .read(&visible.state, &[0; 5], 0x0840_0000)
            .abs_diff(expected(-0.75))
            <= 1
    );
    assert!(
        snapshot
            .read(&visible.state, &[0; 5], 0x0840_0020)
            .abs_diff(expected(-0.5))
            <= 1
    );
}

#[test]
fn batching_preserves_overlapping_colour_and_depth() {
    use alchemii_render::Draw;

    let Some(mut gpu) = gpu(1) else {
        println!("GPU batch comparison skipped: no GPU device");
        return;
    };
    for format in [0, 65] {
        let state = scene_state(
            16,
            4,
            &[
                (0x28, 0),
                (0xc0, 0x8_fff0),
                (0xc1, 0x8_ff80),
                (0x40, 0x13),
                (0x41, 0x439),
                (0x42, 0x180),
                (0x43, format),
                (0xf3, 128 | (4 << 16) | (7 << 19)),
            ],
        );
        let mut capture = |flush_each| {
            gpu.push(Command::Clear(Clear {
                rect: Rect {
                    x: 0,
                    y: 0,
                    width: 16,
                    height: 4,
                },
                colour: [0; 4],
                colour_mask: true,
                alpha_mask: true,
                depth: Some(0xffffff),
                format: format & 7,
            }));
            for (x, z) in [(0., -0.5), (4., -0.75), (8., -0.625)] {
                let mut vertices = quad(x, 0., 8., 4.);
                for vertex in &mut vertices {
                    vertex.position[2] = z;
                }
                gpu.draw(&Draw {
                    state: state.clone(),
                    primitive: Primitive::Quads,
                    vertices,
                    colours: [[219, 84, 69, 192], [0; 4], [0; 4], [0; 4]],
                    constants: [[0; 4]; 4],
                    copy_dependencies: Vec::new(),
                    images: [const { None }; 8],
                });
                if flush_each {
                    gpu.flush();
                }
            }
            let snapshot = gpu.read_efb_wait().expect("GPU snapshot");
            let pe = [0, 0, 0, 0, 2];
            (0..4)
                .flat_map(|y| (0..16).map(move |x| (y << 12) | (x << 2)))
                .map(|address| {
                    [
                        snapshot.read(&state, &pe, address),
                        snapshot.read(&state, &pe, address | (1 << 22)),
                    ]
                })
                .collect::<Vec<_>>()
        };
        let separate = capture(true);
        assert!(separate.iter().any(|&[colour, _]| colour & 0xffffff != 0));
        assert_eq!(capture(false), separate);
    }
}

#[test]
fn batch_reuses_an_earlier_identical_uniform_block() {
    use alchemii_render::Draw;

    let Some(mut gpu) = gpu(1) else {
        println!("GPU uniform reuse skipped: no GPU device");
        return;
    };
    let state = scene_state(16, 4, &[(0x28, 0), (0xc0, 0x8_fff0), (0xc1, 0x8_ff80)]);
    let mut capture = |flush_each| {
        gpu.push(Command::Clear(Clear {
            rect: Rect {
                x: 0,
                y: 0,
                width: 16,
                height: 4,
            },
            colour: [0; 4],
            colour_mask: true,
            alpha_mask: true,
            depth: Some(0xffffff),
            format: 0,
        }));
        let before = gpu.statistics();
        // The third draw returns to the first draw's colour after a different one.
        for (x, colour) in [
            (0., [219, 84, 69, 255]),
            (5., [12, 200, 40, 255]),
            (10., [219, 84, 69, 255]),
        ] {
            gpu.draw(&Draw {
                state: state.clone(),
                primitive: Primitive::Quads,
                vertices: quad(x, 0., 5., 4.),
                colours: [colour, [0; 4], [0; 4], [0; 4]],
                constants: [[0; 4]; 4],
                copy_dependencies: Vec::new(),
                images: [const { None }; 8],
            });
            if flush_each {
                gpu.flush();
            }
        }
        let after = gpu.statistics();
        let snapshot = gpu.read_efb_wait().expect("GPU snapshot");
        let pe = [0, 0, 0, 0, 2];
        let pixels = (0..4)
            .flat_map(|y| (0..16).map(move |x| (y << 12) | (x << 2)))
            .map(|address| snapshot.read(&state, &pe, address))
            .collect::<Vec<_>>();
        (
            pixels,
            after.uniform_reuses - before.uniform_reuses,
            after.uniform_blocks - before.uniform_blocks,
        )
    };
    let (separate, reuses, blocks) = capture(true);
    assert_eq!((reuses, blocks), (0, 3));
    assert!(separate.iter().any(|&colour| colour & 0xffffff != 0));
    let (batched, reuses, blocks) = capture(false);
    assert_eq!((reuses, blocks), (1, 2));
    assert_eq!(batched, separate);
}

#[test]
fn mip_selection_matches_expanded_triangles() {
    use alchemii_render::{Draw, Image};
    use std::sync::Arc;

    let Some(mut gpu) = gpu(1) else {
        println!("Mip selection test skipped: no GPU device");
        return;
    };
    // Outside Metal, the host lets these draws share their vertices through indices.
    let share = !cfg!(target_os = "macos");
    let state = scene_state(
        64,
        64,
        &[(0x30, 63), (0x31, 63), (0x80, 0xd5), (0x84, 0x3000)],
    );
    // Each mip is a solid shade, so a change in the texture gradients is
    // visible even when the interpolated texture coordinates are unchanged.
    let image = Arc::new(Image {
        key_mip: None,
        key_unavailable: false,
        retained_mips: None,
        id: 1,
        size: [64, 64],
        format: 1,
        source: None,
        levels: (0..4)
            .map(|mip| vec![32 + mip * 64; (64 >> mip) * (64 >> mip)])
            .collect(),
        palette: None,
    });
    let corners = quad(4., 4., 56., 56.);
    let mut strip = [1, 0, 2, 3].map(|i| corners[i]);
    for (vertex, uv) in strip
        .iter_mut()
        .zip([[0., 0.], [0.0625, 0.], [0., 0.0625], [8., 8.]])
    {
        vertex.textures[0] = uv;
    }
    // The picture, and the vertices the draw packed.
    let capture = |gpu: &mut Renderer, primitive, vertices| {
        let before = gpu.statistics().flushes.vertices;
        gpu.push(Command::Clear(Clear {
            rect: Rect {
                x: 0,
                y: 0,
                width: 64,
                height: 64,
            },
            colour: [0; 4],
            colour_mask: true,
            alpha_mask: true,
            depth: Some(0xffffff),
            format: 0,
        }));
        gpu.draw(&Draw {
            state: state.clone(),
            primitive,
            vertices,
            colours: [[0; 4]; 4],
            constants: [[0; 4]; 4],
            copy_dependencies: Vec::new(),
            images: std::array::from_fn(|unit| (unit == 0).then(|| Arc::clone(&image))),
        });
        let pic = picture(gpu, &state, [64, 64]);
        let packed = gpu.statistics().flushes.vertices - before;
        (gpu.capture(pic).unwrap().rgb, packed)
    };
    for shared in [false, true] {
        if shared {
            if !share {
                break;
            }
            gpu.share_gradient_vertices();
        }
        for (primitive, order, triangles) in [
            (Primitive::TriangleStrip, [0, 1, 2, 3], [0, 1, 2, 1, 3, 2]),
            (Primitive::Quads, [2, 0, 1, 3], [2, 0, 1, 2, 1, 3]),
            (Primitive::TriangleFan, [2, 0, 1, 3], [2, 0, 1, 2, 1, 3]),
        ] {
            let (reference, _) = capture(
                &mut gpu,
                Primitive::Triangles,
                triangles.map(|i| strip[i]).into(),
            );
            assert!(reference.contains(&32) && reference.contains(&224));
            let (actual, packed) = capture(&mut gpu, primitive, order.map(|i| strip[i]).into());
            assert_eq!(packed, if shared { 4 } else { 6 }, "{primitive:?} vertices");
            assert_eq!(actual.len(), reference.len());
            assert_eq!(
                actual
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(reference.as_chunks::<3>().0)
                    .filter(|(a, b)| a != b)
                    .count(),
                0,
                "{primitive:?} mip selection differs from the expanded triangles (shared {shared})"
            );
        }
    }
}

#[path = "display_enhancements/mod.rs"]
mod display_enhancements;
#[cfg(not(target_arch = "wasm32"))]
#[path = "smoke/texture_packs.rs"]
mod texture_packs;

#[test]
fn display_weaves_interlaced_rows_without_changing_field_capture() {
    let Some(mut gpu) = gpu(1) else {
        return;
    };
    let mut field = |even, interlaced, rows: [[u8; 3]; 2]| {
        gpu.push(Command::Present(Present {
            frame: Frame {
                number: u64::from(even),
                time: 0,
                field_cycles: 0,
                width: 2,
                height: 2,
                even,
                interlaced,
                rgb: rows
                    .into_iter()
                    .flat_map(|rgb| [rgb; 2])
                    .flatten()
                    .collect(),
            },
            range: None,
            stride: 4,
            yuyv: None,
            bands: Vec::new(),
        }))
        .unwrap()
    };
    let top = field(false, true, [[30, 0, 0], [90, 0, 0]]);
    let bottom = field(true, true, [[60, 0, 0], [120, 0, 0]]);
    let progressive = field(true, false, [[50, 0, 0], [100, 0, 0]]);
    assert!(top.for_display(None).is_none());
    assert!(top.for_display(Some(&top)).is_none());
    assert!(top.for_display(Some(&progressive)).is_none());
    assert!(progressive.for_display(None).is_some());

    let texture = OwnedTexture::new(
        gpu.backend(),
        TextureDesc::new(2, 4, Roles::TARGET | Roles::COPY_SOURCE),
    );
    // The first two pixels of each target row.
    let readback = |gpu: &Renderer| {
        gpu_test::read_texture(gpu.backend(), texture.id, [2, 4])
            .chunks(8)
            .map(<[u8]>::to_vec)
            .collect::<Vec<_>>()
    };
    let whole = [0., 0., 2., 4.];

    for (current, previous) in [(&top, &bottom), (&bottom, &top)] {
        let display = current.for_display(Some(previous)).unwrap();
        gpu.present_display(&display, texture.id, texture.format(), whole);
        for (row, red) in readback(&gpu).into_iter().zip([30, 60, 90, 120]) {
            assert_eq!(row, [red, 0, 0, 255, red, 0, 0, 255]);
        }
    }
    // A progressive 2x2 field stretched to 4 rows filters: the middle rows mix 50 and 100.
    let display = progressive.for_display(None).unwrap();
    gpu.present_display(&display, texture.id, texture.format(), whole);
    let rows = readback(&gpu);
    for row in &rows[1..3] {
        assert!((51..100).contains(&row[0]), "{rows:?}");
    }
    assert_eq!(
        gpu.capture(top).unwrap().rgb,
        [30, 0, 0, 30, 0, 0, 90, 0, 0, 90, 0, 0]
    );
}

#[test]
fn passes_without_depth_keep_the_depth_buffer_and_carry_fills_past_copies() {
    use alchemii_render::Draw;

    let Some(mut gpu) = gpu(1) else {
        println!("GPU depth-free pass test skipped: no GPU device");
        return;
    };
    let registers = |z| {
        scene_state(
            16,
            4,
            &[
                (0x28, 0),
                (0xc0, 0x8_fff0),
                (0xc1, 0x8_ff80),
                (0x40, z),
                (0x42, 0x180),
                (0x43, 0),
                (0xf3, 128 | (4 << 16) | (7 << 19)),
            ],
        )
    };
    // Depth tested and written, then neither tested nor written.
    let (tested, free) = (registers(0x13), registers(0));
    let draw = |gpu: &mut Renderer, state: &State, x, colour| {
        let mut vertices = quad(x, 0., 8., 4.);
        for vertex in &mut vertices {
            vertex.position[2] = -0.5;
        }
        gpu.draw(&Draw {
            state: state.clone(),
            primitive: Primitive::Quads,
            vertices,
            colours: [colour, [0; 4], [0; 4], [0; 4]],
            constants: [[0; 4]; 4],
            copy_dependencies: Vec::new(),
            images: [const { None }; 8],
        });
    };
    let clear = |x, width, depth| {
        Command::Clear(Clear {
            rect: Rect {
                x,
                y: 0,
                width,
                height: 4,
            },
            colour: [40, 50, 60, 255],
            colour_mask: true,
            alpha_mask: true,
            depth,
            format: 0,
        })
    };
    gpu.push(clear(0, 16, Some(0xffffff)));
    draw(&mut gpu, &tested, 0., [219, 84, 69, 255]);
    gpu.flush();
    let pe = [0, 0, 0, 0, 2];
    let read = |gpu: &mut Renderer| {
        let snapshot = gpu.read_efb_wait().expect("GPU snapshot");
        (0..4)
            .flat_map(|y| (0..16).map(move |x| (x, (y << 12) | (x << 2))))
            .map(|(x, address)| {
                (
                    x,
                    snapshot.read(&tested, &pe, address) & 0xffffff,
                    snapshot.read(&tested, &pe, address | (1 << 22)),
                )
            })
            .collect::<Vec<_>>()
    };
    let before = read(&mut gpu);
    assert!(before.iter().any(|&(_, _, depth)| depth != 0xffffff));

    // A pass of depth-free draws, then a colour clear carried past a copy of other pixels into
    // the next pass.
    draw(&mut gpu, &free, 4., [10, 200, 30, 255]);
    gpu.flush();
    gpu.push(clear(12, 4, None));
    let range = Range {
        address: 0x10000,
        bytes: 8 * 4 * 4,
        generation: 1,
    };
    gpu.push(Command::Copy(Box::new(Copy {
        pending_ram: false,
        state: tested.clone(),
        control: 6 << 4,
        rect: Rect {
            x: 0,
            y: 0,
            width: 8,
            height: 4,
        },
        destination: range.address,
        stride: 64,
        range: Some(range),
    })));
    let after = read(&mut gpu);
    for (&(x, colour, depth), &(_, old_colour, old_depth)) in after.iter().zip(&before) {
        assert_eq!(depth, old_depth, "depth at x {x}");
        match x {
            0..4 => assert_eq!(colour, old_colour, "colour at x {x}"),
            12.. => assert_eq!(colour, 0x28323c, "cleared colour at x {x}"),
            _ => assert_ne!(colour, old_colour, "drawn colour at x {x}"),
        }
    }
}

#[test]
fn fills_in_a_copys_filter_rows_are_not_carried_past_it() {
    // A copy of rows 2 to 4 whose filter weighs the rows above and below: a colour fill of row
    // 1 or 5 changes it and must be drawn first; rows 0 and 6 change nothing.
    let copy_state = scene_state(
        16,
        8,
        &[
            (0x53, 10 | (10 << 6) | (12 << 12) | (12 << 18)),
            (0x54, (10 << 6) | (10 << 12)),
        ],
    );
    let range = Range {
        address: 0x10000,
        bytes: 2048,
        generation: 1,
    };
    for scale in [1, 2] {
        let copy = |fill_row: Option<u32>, flush: bool| {
            let mut gpu = gpu(scale)?;
            let clear = |y, height, colour| {
                Command::Clear(Clear {
                    rect: Rect {
                        x: 0,
                        y,
                        width: 16,
                        height,
                    },
                    colour,
                    colour_mask: true,
                    alpha_mask: true,
                    depth: None,
                    format: 0,
                })
            };
            gpu.push(clear(0, 8, [40, 50, 60, 255]));
            gpu.flush();
            if let Some(y) = fill_row {
                gpu.push(clear(y, 1, [200, 10, 100, 255]));
            }
            if flush {
                gpu.flush();
            }
            gpu.push(Command::Copy(Box::new(Copy {
                pending_ram: true,
                state: copy_state.clone(),
                control: 6 << 4,
                rect: Rect {
                    x: 0,
                    y: 2,
                    width: 8,
                    height: 3,
                },
                destination: range.address,
                stride: 256,
                range: Some(range),
            })));
            Some(gpu.read_copy_wait(range).expect("copy pixels").rgba)
        };
        let Some(plain) = copy(None, false) else {
            println!("Filter row fill test skipped: no GPU device");
            return;
        };
        for row in [1, 5] {
            let flushed = copy(Some(row), true).unwrap();
            assert_ne!(flushed, plain, "row {row} at scale {scale}");
            assert_eq!(
                copy(Some(row), false).unwrap(),
                flushed,
                "row {row} at scale {scale}"
            );
        }
        for row in [0, 6] {
            assert_eq!(
                copy(Some(row), false).unwrap(),
                plain,
                "row {row} at scale {scale}"
            );
        }
    }
}

/// A renderer that draws new states with the general pipeline until their own is compiled
/// shows what one that waits shows, before, while and after.
#[test]
fn a_new_state_draws_the_same_while_its_pipeline_compiles() {
    use alchemii_render::Draw;

    let (Some(mut waits), Some(mut goes_on)) = (gpu(1), gpu(1)) else {
        println!("First-visit comparison skipped: no GPU device");
        return;
    };
    goes_on.draw_while_compiling();
    let shown = |gpu: &mut Renderer, format: u32, colour_op: u32| {
        gpu.push(Command::Clear(Clear {
            rect: Rect {
                x: 0,
                y: 0,
                width: 16,
                height: 4,
            },
            colour: [20, 90, 160, 30],
            colour_mask: true,
            alpha_mask: true,
            depth: Some(0xffffff),
            format: format & 7,
        }));
        let state = scene_state(
            16,
            4,
            &[
                (0x28, 0),
                (0xc0, 0x8_0000 | colour_op),
                (0xc1, 0x8_ff80),
                (0x40, 0x13),
                (0x41, 0x4b9),
                (0x42, 0x180),
                (0x43, format),
                (0xf3, 128 | (4 << 16) | (7 << 19)),
            ],
        );
        for (x, z) in [(0., -0.5), (4., -0.75), (8., -0.625)] {
            let mut vertices = quad(x, 0., 8., 4.);
            for vertex in &mut vertices {
                vertex.position[2] = z;
            }
            gpu.draw(&Draw {
                state: state.clone(),
                primitive: Primitive::Quads,
                vertices,
                colours: [[219, 84, 69, 192], [0; 4], [0; 4], [0; 4]],
                constants: [[9, 40, 70, 200]; 4],
                copy_dependencies: Vec::new(),
                images: [const { None }; 8],
            });
        }
        let snapshot = gpu.read_efb_wait().expect("GPU snapshot");
        let pe = [0, 0, 0, 0, 2];
        (0..4)
            .flat_map(|y| (0..16).map(move |x| (y << 12) | (x << 2)))
            .map(|address| {
                [
                    snapshot.read(&state, &pe, address),
                    snapshot.read(&state, &pe, address | (1 << 22)),
                ]
            })
            .collect::<Vec<_>>()
    };
    let started = std::time::Instant::now();
    for format in [0, 1, 64, 65] {
        // New states until the general pipeline had one to draw.
        let before = goes_on.statistics().general_draws;
        let mut colour_op = 0;
        while goes_on.statistics().general_draws == before {
            assert!(started.elapsed().as_secs() < 60, "no general pipeline");
            colour_op += 1;
            let expected = shown(&mut waits, format, colour_op);
            assert_eq!(shown(&mut goes_on, format, colour_op), expected);
        }
        // The same state until its own pipelines have taken over.
        let expected = shown(&mut waits, format, colour_op);
        loop {
            assert!(started.elapsed().as_secs() < 60, "still general");
            let before = goes_on.statistics().general_draws;
            assert_eq!(shown(&mut goes_on, format, colour_op), expected);
            if goes_on.statistics().general_draws == before {
                break;
            }
        }
    }
    assert_eq!(waits.statistics().general_draws, 0);
}

#[test]
fn fields_join_the_scaled_copies_their_lines_come_from() {
    let scale = 2;
    let Some(mut gpu) = gpu(scale) else {
        println!("GPU smoke test skipped: no GPU device");
        return;
    };
    // Four strips of two rows, each its own colour, each copied by itself.
    let colours = [[250, 0, 0], [0, 250, 0], [0, 0, 250], [90, 120, 150]];
    let copy_state = state(&[], &[], &[(0x53, (32 << 12) | (32 << 18))]);
    let strips = [0u32, 1, 2, 3].map(|strip| {
        let rect = Rect {
            x: 0,
            y: strip * 2,
            width: 16,
            height: 2,
        };
        let [r, g, b] = colours[strip as usize];
        // The strip's second row is darker.
        for (row, shade) in [(0, 1), (1, 2)] {
            gpu.push(Command::Clear(Clear {
                rect: Rect {
                    y: rect.y + row,
                    height: 1,
                    ..rect
                },
                colour: [r / shade, g / shade, b / shade, 255],
                colour_mask: true,
                alpha_mask: true,
                depth: None,
                format: 0,
            }));
        }
        let range = Range {
            address: 0x4000 + strip * 64,
            bytes: 64,
            generation: u64::from(strip) + 1,
        };
        gpu.push(Command::Copy(Box::new(Copy {
            pending_ram: true,
            state: copy_state.clone(),
            control: 1 << 14,
            rect,
            destination: range.address,
            stride: 32,
            range: Some(range),
        })));
        range
    });
    let mut show = |height: u32, stride, bands: Vec<Band>| {
        let pic = gpu
            .push(Command::Present(Present {
                frame: Frame {
                    number: 0,
                    time: 0,
                    field_cycles: 0,
                    width: 16,
                    height: height as usize,
                    even: false,
                    interlaced: false,
                    rgb: Vec::new(),
                },
                range: Some(Range {
                    address: 0x4000,
                    bytes: ((height - 1) * stride + 32) as usize,
                    generation: 9,
                }),
                stride,
                yuyv: Some([16, 128, 16, 128].repeat((height * stride / 4) as usize)),
                bands,
            }))
            .unwrap();
        let size = pic.size();
        (size, gpu.capture(pic).unwrap().rgb)
    };
    let rows = |rows: &[(usize, u8)]| {
        rows.iter()
            .flat_map(|&(strip, shade)| {
                colours[strip]
                    .map(|c| c / shade)
                    .repeat((16 * scale * scale) as usize)
            })
            .collect::<Vec<u8>>()
    };
    let band = |strip: usize, first, step, lines| Band {
        copy: strips[strip],
        first,
        step,
        lines,
    };
    for parts in 1..=4usize {
        let height = parts as u32 * 2;
        let bands = (0..parts).map(|strip| band(strip, 0, 1, 2)).collect();
        let expected: Vec<_> = (0..parts).flat_map(|s| [(s, 1), (s, 2)]).collect();
        let (size, rgb) = show(height, 32, bands);
        assert_eq!(size, [16 * scale, height * scale], "{parts} parts");
        assert_eq!(rgb, rows(&expected), "{parts} parts");
    }
    // Every other line, and a copy that starts above the field.
    let (_, rgb) = show(3, 64, (0..3).map(|strip| band(strip, 1, 1, 1)).collect());
    assert_eq!(rgb, rows(&[(0, 2), (1, 2), (2, 2)]));
    let (_, rgb) = show(3, 32, vec![band(3, 1, 1, 1), band(1, 0, 1, 2)]);
    assert_eq!(rgb, rows(&[(3, 2), (1, 1), (1, 2)]));
    // A copy the renderer does not have leaves the pixels from RAM.
    let gone = Range {
        generation: 77,
        ..strips[0]
    };
    let (size, rgb) = show(
        2,
        32,
        vec![Band {
            copy: gone,
            first: 0,
            step: 1,
            lines: 2,
        }],
    );
    assert_eq!(size, [16, 2]);
    assert_eq!(rgb, [0; 16 * 2 * 3]);
    assert_eq!(gpu.statistics().joined_fields, 6);
    assert_eq!(gpu.statistics().unscaled_fields, 1);
}
