#[path = "../../../gpu/tests/support/mod.rs"]
mod gpu_test;

use super::*;
use gpu_test::wait;
use alchemii_gpu::Options;

type Renderer = alchemii_gpu::Renderer<gpu_test::Gfx>;
use alchemii_runtime::{
    Frame, RenderMode,
    rendering::{Command, Sink},
};
use std::{cell::RefCell, rc::Rc};

fn renderer() -> Option<Renderer> {
    Some(Renderer::new(gpu_test::gfx()?, Options::default()).unwrap())
}

/// Run the 02b fixtures unchanged on the software machine. Mirror their
/// commands to both GPU paths and compare raw colour and depth after each
/// draw, before any quantisation by the guest read or scanout.
pub(super) fn compare_pipelines(machine: &mut Machine) {
    struct Compare(Renderer, Renderer);
    impl Sink for Compare {
        fn submit(&mut self, mut command: Command) {
            if let Command::Draw(draw) = &command {
                self.0.draw(draw);
                self.1.draw(draw);
                assert!(
                    self.0.read_efb_wait().unwrap() == self.1.read_efb_wait().unwrap(),
                    "general and specialised colour/depth differ at draw {}",
                    self.0.statistics().draws
                );
            } else {
                use alchemii_runtime::rendering::stream::{Reader, Writer};
                let mut bytes = Vec::new();
                Writer::new(&mut bytes).unwrap().push(&mut command).unwrap();
                for renderer in [&mut self.0, &mut self.1] {
                    let mut reader = Reader::new(bytes.as_slice()).unwrap();
                    renderer.push(reader.read().unwrap().unwrap());
                }
            }
        }
    }
    let Some(gpu) = renderer() else {
        println!("04d GPU comparison skipped: no GPU back end");
        return;
    };
    let mut general = Renderer::new(gpu.backend().clone(), Options::default()).unwrap();
    general.force_general_pipelines();
    machine.set_render_sink(RenderMode::Mirror, Compare(gpu, general));
}

struct RenderFrames {
    gpu: Renderer,
    capture: bool,
    frames: Rc<RefCell<Vec<Frame>>>,
}

impl Sink for RenderFrames {
    fn submit(&mut self, command: Command) {
        if let Some(picture) = self.gpu.push(command) {
            let frame = if self.capture {
                self.gpu.capture(picture).unwrap()
            } else {
                picture.frame
            };
            self.frames.borrow_mut().push(frame);
        }
    }
}

struct Discard;
impl Sink for Discard {
    fn submit(&mut self, _: Command) {}
}

fn guest() -> Machine {
    let (words, _) = super::guest::program();
    let mut m = machine(Profile::GameCube);
    let program: Vec<_> = words.into_iter().flat_map(u32::to_be_bytes).collect();
    m.write_physical(0x3100, &program).unwrap();
    m.map_boot_memory();
    m.cpu.msr = alchemii_runtime::ppc::MSR_IR | alchemii_runtime::ppc::MSR_DR;
    m.cpu.pc = 0x8000_3100;
    m.force_fallback(true);
    m
}

#[test]
fn gpu_guest_picture_matches_software_and_tracks_xfb_overwrites() {
    let Some(gpu) = renderer() else {
        println!("Guest picture comparison skipped: no GPU back end");
        return;
    };
    let mut original = None;
    for (exact, general) in [(true, false), (true, true), (false, false), (false, true)] {
        let mut render = Renderer::new(gpu.backend().clone(), Options::default()).unwrap();
        if general {
            render.force_general_pipelines();
        }
        let mut machine = guest();
        let frames = Rc::new(RefCell::new(Vec::new()));
        machine.set_render_sink(
            if exact {
                RenderMode::Mirror
            } else {
                RenderMode::External
            },
            RenderFrames {
                gpu: render,
                capture: true,
                frames: Rc::clone(&frames),
            },
        );
        for _ in 0..10 {
            assert_eq!(machine.run(400), Stop::Budget);
            if !frames.borrow().is_empty() {
                break;
            }
        }
        let expected = super::guest::expected_rgb();
        let actual = frames.borrow();
        assert_eq!(actual[0].rgb.len(), expected.len());
        assert_eq!(
            &actual[0].rgb,
            original.get_or_insert_with(|| actual[0].rgb.clone())
        );
        let max_error = actual[0]
            .rgb
            .iter()
            .zip(expected)
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap();
        assert!(
            max_error <= 2,
            "GPU versus software maximum channel error: {max_error}"
        );
        println!("exact copies {exact}: maximum RGB difference {max_error}");
        drop(actual);
        // A CPU write to the XFB must override its retained GPU picture.
        machine
            .write_physical(COPY_OUT, &[235, 128, 235, 128].repeat(8))
            .unwrap();
        frames.borrow_mut().clear();
        for _ in 0..10 {
            assert_eq!(machine.run(400), Stop::Budget);
            if !frames.borrow().is_empty() {
                break;
            }
        }
        assert_eq!(frames.borrow()[0].rgb, vec![255; 16 * 3]);
    }
}

#[test]
fn gpu_and_discard_preserve_guest_state_at_each_field() {
    let Some(gpu) = renderer() else {
        println!("Guest-state comparison skipped: no GPU back end");
        return;
    };
    let mut rendered = guest();
    let mut discarded = guest();
    let fields = Rc::new(RefCell::new(Vec::new()));
    rendered.set_render_sink(
        RenderMode::External,
        RenderFrames {
            gpu,
            capture: false,
            frames: Rc::clone(&fields),
        },
    );
    discarded.set_render_sink(RenderMode::External, Discard);
    for number in 0..3 {
        while fields.borrow().len() <= number {
            assert_eq!(rendered.run(10_000), Stop::Budget);
            assert_eq!(discarded.run(10_000), Stop::Budget);
        }
        assert_eq!(rendered.time, discarded.time);
        assert!(
            rendered.save_state().unwrap() == discarded.save_state().unwrap(),
            "guest snapshot differed at field {number}"
        );
    }
}

#[test]
fn gpu_clear_and_copy_matches_software_picture() {
    use alchemii_runtime::hw::VI;

    let Some(gpu) = renderer() else {
        println!("Clear and copy comparison skipped: no GPU back end");
        return;
    };
    let frames = Rc::new(RefCell::new(Vec::new()));
    let mut machine = machine(Profile::GameCube);
    machine.set_render_sink(
        RenderMode::Mirror,
        RenderFrames {
            gpu,
            capture: true,
            frames: Rc::clone(&frames),
        },
    );
    fifo_setup(&mut machine);
    registers(
        &mut machine,
        &[
            (0x41, 8),
            (0x4a, 15),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 1),
            (0x4f, 255),
            (0x53, FILTER_CENTER),
            (0x52, (1 << 11) | (1 << 14)),
            (0x52, (1 << 11) | (1 << 14)),
        ],
    );
    assert_eq!(
        machine.ram(COPY_OUT, 32).unwrap(),
        [82, 90, 82, 240].repeat(8)
    );
    put(&mut machine, VI + 4, 4, 10);
    put(&mut machine, VI + 0x1c, 4, COPY_OUT.into());
    put(&mut machine, VI + 0x48, 4, 0x0102_0000);
    put(&mut machine, VI, 4, 0x0011_0005);
    at(&mut machine, 2_000);
    let frames = frames.borrow();
    let max_error = frames[0]
        .rgb
        .iter()
        .zip([255, 1, 0].repeat(16))
        .map(|(a, b)| a.abs_diff(b))
        .max();
    assert_eq!(max_error, Some(1));
}

#[test]
fn copied_texture_draws_and_ram_overwrites_in_both_copy_modes() {
    use alchemii_runtime::hw::VI;
    const XFB: u32 = 0xb000;

    let Some(gpu) = renderer() else {
        println!("Copy-mode comparison skipped: no GPU back end");
        return;
    };
    for exact in [false, true] {
        let mut m = machine(Profile::GameCube);
        let frames = Rc::new(RefCell::new(Vec::new()));
        m.set_render_sink(
            if exact {
                RenderMode::Mirror
            } else {
                RenderMode::External
            },
            RenderFrames {
                gpu: Renderer::new(gpu.backend().clone(), Options::default()).unwrap(),
                capture: true,
                frames: Rc::clone(&frames),
            },
        );
        fifo_setup(&mut m);
        m.write_physical(COPY_OUT, &[11; 32]).unwrap();
        let mut setup = projection(16, 2);
        texture_coordinates(&mut setup);
        bp_commands(
            &mut setup,
            &[
                (0x88, (1 << 20) | (3 << 10) | 7),
                (0x94, COPY_OUT >> 5),
                (0x4a, (3 << 10) | 7),
                (0x4b, COPY_OUT >> 5),
                (0x4d, 1),
                (0x4f, 111),
                (0x53, FILTER_CENTER),
                (0x52, (1 << 11) | copy_format(1)),
                (0x52, copy_format(1)),
            ],
        );
        stream(&mut m, &setup);
        assert_eq!(
            m.ram(COPY_OUT, 32).unwrap(),
            &[if exact { 111 } else { 11 }; 32]
        );

        put(&mut m, VI + 4, 4, 10);
        put(&mut m, VI + 0x1c, 4, XFB.into());
        put(&mut m, VI + 0x48, 4, 0x0102_0000);
        put(&mut m, VI, 4, 0x0011_0005);
        let mut draw = Vec::new();
        draw_command(
            &mut draw,
            0x80,
            &rectangle(16., 2., -0.5),
            Some(&[[0.; 2]; 4]),
        );
        bp_commands(&mut draw, &[(0x4a, 15), (0x4b, XFB >> 5), (0x52, 1 << 14)]);
        for (i, expected) in [111, 198].into_iter().enumerate() {
            if i == 1 {
                for offset in (0..32).step_by(4) {
                    put(
                        &mut m,
                        COPY_OUT + offset,
                        4,
                        u32::from_be_bytes([expected; 4]).into(),
                    );
                }
            }
            stream(&mut m, &draw);
            for _ in 0..10 {
                if frames.borrow().len() > i {
                    break;
                }
                assert_eq!(m.run(400), Stop::Budget);
            }
            assert_eq!(frames.borrow()[i].rgb, vec![expected; 16 * 3]);
        }
    }
}

#[test]
fn widescreen_modes_keep_gpu_fields_at_both_scales_and_copy_policies() {
    use alchemii_gpu::{PresentationOptions, WidescreenHud};
    use alchemii_render::{WindowAspect, WindowField};

    let Some(gfx) = gpu_test::gfx() else {
        println!("Aspect comparison skipped: no GPU back end");
        return;
    };

    struct DisplaySink {
        gpu: Renderer,
        field: WindowField,
        frames: Rc<RefCell<Vec<DisplayField>>>,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct DisplayField {
        wide: bool,
        widened: bool,
        texture_size: [u32; 2],
        pixels: super::aspect::FieldDigest,
        draws: u64,
        shaders: u64,
    }

    impl Sink for DisplaySink {
        fn window_field(&mut self, field: WindowField) {
            self.field = field;
        }

        fn read_efb(&mut self, state: &alchemii_gx::State, pe: &[u16; 5], address: u32) -> u32 {
            self.gpu.read_efb_wait().unwrap().read(state, pe, address)
        }

        fn submit(&mut self, command: Command) {
            if let Some(picture) = self.gpu.push_for_window(command, self.field) {
                let texture_size = picture.size();
                let widened = picture.is_widened();
                let frame = self.gpu.capture(picture).unwrap();
                let stats = self.gpu.statistics();
                self.frames.borrow_mut().push(DisplayField {
                    wide: self.field.aspect == WindowAspect::Anamorphic || widened,
                    widened,
                    texture_size,
                    pixels: super::aspect::frame_digest(&frame),
                    draws: stats.draws,
                    shaders: stats.shaders,
                });
            }
        }
    }

    for scale in [1, 2] {
        for mode in [RenderMode::Mirror, RenderMode::External] {
            for interlaced in [false, true] {
                let run = |detect, auto, preference| {
                    let frames = Rc::new(RefCell::new(Vec::new()));
                    let (_, guest) =
                        super::aspect::run(detect, interlaced, preference, |machine| {
                            let mut gpu = Renderer::new(
                                gfx.clone(),
                                Options {
                                    scale,
                                    efb_readbacks: false,
                                },
                            )
                            .unwrap();
                            if auto {
                                wait(gpu.configure_widescreen(
                                    WidescreenHud::Center,
                                    PresentationOptions::default(),
                                ))
                                .unwrap();
                            }
                            machine.set_render_sink(
                                mode,
                                DisplaySink {
                                    gpu,
                                    field: WindowField::default(),
                                    frames: frames.clone(),
                                },
                            );
                        });
                    let fields = Rc::try_unwrap(frames).unwrap().into_inner();
                    (fields, guest)
                };
                let (off, off_guest) = run(false, false, None);
                let (mut aspect, aspect_guest) = run(true, false, None);
                let (mut auto, auto_guest) = run(true, true, None);
                assert_eq!(off_guest, aspect_guest);
                assert_eq!(off_guest, auto_guest);
                let repeat = |values: [bool; 10]| {
                    values
                        .into_iter()
                        .flat_map(|wide| std::iter::repeat_n(wide, if interlaced { 2 } else { 1 }))
                        .collect::<Vec<_>>()
                };
                assert_eq!(
                    aspect.iter().map(|field| field.wide).collect::<Vec<_>>(),
                    repeat([
                        false, false, false, false, true, true, true, false, false, false
                    ])
                );
                let expected = repeat([
                    true, false, true, true, false, false, false, true, false, true,
                ]);
                assert_eq!(
                    auto.iter().map(|field| field.widened).collect::<Vec<_>>(),
                    expected
                );
                for field in aspect.iter_mut().chain(&mut auto) {
                    field.wide = false;
                    field.widened = false;
                }
                assert_eq!(off, aspect);
                assert_eq!(off, auto);
                if scale == 1 && !interlaced {
                    let (with_wii, guest) = run(true, true, Some(true));
                    assert_eq!(guest, run(false, false, Some(true)).1);
                    assert_eq!(
                        with_wii
                            .iter()
                            .map(|field| field.widened)
                            .collect::<Vec<_>>(),
                        repeat([
                            false, false, true, true, false, false, false, true, false, true
                        ])
                    );
                    assert!(with_wii[0].wide);
                    assert!(!with_wii[8].wide);
                }
            }
        }
    }
}

#[test]
fn display_options_preserve_guest_state_and_vi_fields_with_both_copy_policies() {
    use alchemii_gpu::{PresentationOptions, WidescreenHud};
    use alchemii_render::WindowField;
    use alchemii_runtime::hw::VI;
    use std::cell::Cell;

    struct Observe {
        gpu: Renderer,
        fields: Rc<RefCell<Vec<Frame>>>,
        widened: Rc<Cell<bool>>,
        field: WindowField,
    }

    impl Sink for Observe {
        fn window_field(&mut self, field: WindowField) {
            self.field = field;
        }

        fn submit(&mut self, command: Command) {
            if let Some(picture) = self.gpu.push_for_window(command, self.field) {
                self.widened.set(self.widened.get() || picture.is_widened());
                self.fields
                    .borrow_mut()
                    .push(self.gpu.capture(picture).unwrap());
            }
        }

        fn samples_retained_textures(&self) -> bool {
            true
        }

        fn read_efb(&mut self, state: &alchemii_gx::State, pe: &[u16; 5], address: u32) -> u32 {
            self.gpu.read_efb_wait().unwrap().read(state, pe, address)
        }

        fn read_copy(
            &mut self,
            range: alchemii_render::Range,
        ) -> Option<alchemii_render::CopyPixels> {
            self.gpu.read_copy_wait(range)
        }
    }

    let Some(gfx) = gpu_test::gfx() else {
        eprintln!("Guest isolation fixture skipped: no GPU back end");
        return;
    };
    for exact in [false, true] {
        let observe = |anisotropy, msaa, auto| {
            let mut gpu = Renderer::new(
                gfx.clone(),
                Options {
                    scale: 1,
                    efb_readbacks: false,
                },
            )
            .unwrap();
            let options = PresentationOptions {
                anisotropy,
                msaa,
                ..Default::default()
            };
            if auto {
                wait(gpu.configure_widescreen(WidescreenHud::Center, options)).unwrap();
            } else {
                wait(gpu.configure_presentation(options)).unwrap();
            }
            let widened = Rc::new(Cell::new(false));
            let fields = Rc::new(RefCell::new(Vec::new()));
            let mut m = guest();
            m.set_render_sink(
                if exact {
                    RenderMode::Mirror
                } else {
                    RenderMode::External
                },
                Observe {
                    gpu,
                    fields: Rc::clone(&fields),
                    widened: Rc::clone(&widened),
                    field: WindowField::default(),
                },
            );
            if auto {
                m.detect_display_aspect();
            }
            // Run the assembled PPC program through its first field.
            while fields.borrow().is_empty() {
                assert!(m.time < 10_000);
                assert_eq!(m.run(200), Stop::Budget);
            }

            // Issue the rest of the fixture directly at physical MMIO addresses.
            m.cpu.msr &= !(alchemii_runtime::ppc::MSR_IR | alchemii_runtime::ppc::MSR_DR);
            m.cpu.pc &= 0x1fff_ffff;
            let colour_efb = 0x0800_0000;
            let depth_efb = 0x0840_0000;
            put(&mut m, PE, 2, 0x1f);
            put(&mut m, PE + 2, 2, 24);
            put(&mut m, colour_efb, 4, 0xff33_5599);
            put(&mut m, depth_efb, 4, 0x12_3456);
            let mut observed = vec![get(&mut m, colour_efb, 4), get(&mut m, depth_efb, 4)];
            assert_eq!(observed[0] & 0xff_ffff, 0x335599);
            assert_eq!(observed[1], 0x123456);

            for register in [0x10, 0x12, 0x14, 0x16] {
                observed.push(get(&mut m, CP + register, 2));
            }

            // Copy 4x4 tiles using the same RGBA8 layout for EFB colour and depth.
            for (format, address) in [(0, 0x9000u32), (3, 0x9100)] {
                registers(
                    &mut m,
                    &[
                        (0x43, format),
                        (0x4a, 3 | 3 << 10),
                        (0x4b, address >> 5),
                        (0x4d, 2),
                        (0x52, 6 << 4),
                    ],
                );
            }
            put(&mut m, PE + 0xa, 2, 3);
            registers(&mut m, &[(0x48, 0x1234), (0x45, 2)]);
            for _ in 0..2_000 {
                let next = m.time + 1;
                at(&mut m, next);
                observed.push(get(&mut m, PE + 0xa, 2));
                observed.push(get(&mut m, PE + 0xe, 2));
                observed.push(get(&mut m, PI, 4) & 0x600);
                if observed.last() == Some(&0x600) {
                    break;
                }
            }
            assert_eq!(observed.last(), Some(&0x600));
            let bytes = [0x9000, 0x9100].map(|address| {
                (0..16)
                    .map(|word| get(&mut m, address + word * 4, 4))
                    .collect::<Vec<_>>()
            });
            assert_ne!(bytes[0], bytes[1]);

            let mut commands = projection(16, 8);
            texture_coordinates(&mut commands);
            // Draw the colour copy with a perspective projection, then draw a
            // nearer shape using the depth copy as its colour texture.
            super::guest::xf(
                &mut commands,
                0x1020,
                &[1.0f32, 0., 1., 0., 0., -0.1, 0.].map(f32::to_bits),
            );
            bp_commands(
                &mut commands,
                &[
                    (0x43, 0),
                    (0x40, 0x13),
                    (0x80, 4 << 5),
                    (0x88, 6 << 20 | 3 << 10 | 3),
                    (0x94, 0x9000 >> 5),
                    (0x30, 3),
                    (0x31, 3),
                ],
            );
            draw_command(
                &mut commands,
                0x90,
                &[[-0.5, -0.5, -1.0], [0.75, -0.5, -1.0], [0., 0.75, -1.0]],
                Some(&[[0., 0.], [1., 0.], [0.5, 1.]]),
            );
            bp_commands(&mut commands, &[(0x94, 0x9100 >> 5)]);
            draw_command(
                &mut commands,
                0x90,
                &[[-0.5, 0.5, -0.75], [0.5, 0.5, -0.75], [0., -0.5, -0.75]],
                Some(&[[0., 0.], [1., 0.], [0.5, 1.]]),
            );
            bp_commands(
                &mut commands,
                &[
                    (0x4a, 15),
                    (0x4b, COPY_OUT >> 5),
                    (0x4d, 1),
                    (0x41, 24),
                    (0x52, (1 << 14) | (1 << 11)),
                ],
            );
            stream(&mut m, &commands);
            let before = fields.borrow().len();
            let until = m.time + 10_000;
            while fields.borrow().len() <= before {
                assert!(m.time < until);
                assert_eq!(m.run(200), Stop::Budget);
            }
            observed.push(get(&mut m, COPY_OUT, 4));
            put(&mut m, VI + 0x1c, 4, COPY_OUT.into());
            m.write_physical(COPY_OUT, &[235, 128, 235, 128].repeat(8))
                .unwrap();
            let before = fields.borrow().len();
            while fields.borrow().len() <= before {
                assert!(m.time < until);
                assert_eq!(m.run(200), Stop::Budget);
            }
            assert_eq!(fields.borrow().last().unwrap().rgb, vec![255; 16 * 3]);

            // The preceding display copy cleared all components of this 16x1
            // source. Vertices beyond the ordinary frustum now appear only in
            // the window's independent image.
            let mut commands = projection(16, 1);
            super::guest::xf(
                &mut commands,
                0x1020,
                &[1.0f32, 0., 4. / 3., 0., 0., -0.5, 0.].map(f32::to_bits),
            );
            draw_command(
                &mut commands,
                0x90,
                &[[1.02, -0.4, -1.0], [1.25, -0.4, -1.0], [1.15, 0.4, -1.0]],
                None,
            );
            bp_commands(&mut commands, &[(0x52, 1 << 14)]);
            stream(&mut m, &commands);
            let before = fields.borrow().len();
            while fields.borrow().len() <= before {
                assert!(m.time < until);
                assert_eq!(m.run(200), Stop::Budget);
            }
            assert_eq!(widened.get(), auto);

            let fields: Vec<_> = fields
                .borrow()
                .iter()
                .map(|f| {
                    (
                        f.number,
                        f.time,
                        f.field_cycles,
                        f.even,
                        f.interlaced,
                        f.rgb.clone(),
                    )
                })
                .collect();
            (observed, bytes, fields, m.save_state().unwrap())
        };
        let reference = observe(1, 1, false);
        for (anisotropy, msaa, auto) in [
            (16, 1, false),
            (1, 4, false),
            (16, 4, false),
            (1, 1, true),
            (16, 4, true),
        ] {
            let (reads, copies, fields, state) = observe(anisotropy, msaa, auto);
            assert_eq!(reads, reference.0);
            assert_eq!(copies, reference.1);
            assert_eq!(fields, reference.2);
            assert!(state == reference.3, "serialized guest state differs");
        }
    }
}

#[test]
fn live_presentation_scale_preserves_guest_fields_until_a_defining_clear() {
    use alchemii_gpu::{PreparedImage, WindowImage};
    use alchemii_render::WindowField;

    type Trace = Vec<(super::aspect::FieldDigest, bool, [u32; 2])>;

    struct Observe {
        gpu: Renderer,
        edit: Option<PreparedImage<gpu_test::Gfx>>,
        field: WindowField,
        trace: Rc<RefCell<Trace>>,
    }

    impl Sink for Observe {
        fn window_field(&mut self, field: WindowField) {
            self.field = field;
        }

        fn submit(&mut self, command: Command) {
            if matches!(command, Command::Present(_))
                && self.trace.borrow().len() == 1
                && let Some(edit) = self.edit.take()
            {
                self.gpu.apply_window_image(edit, true);
            }
            if let Some(picture) = self.gpu.push_for_window(command, self.field) {
                let window_size = picture.window_size();
                let enhanced = picture.has_enhanced_image();
                let frame = self.gpu.capture(picture).unwrap();
                self.trace.borrow_mut().push((
                    super::aspect::frame_digest(&frame),
                    enhanced,
                    window_size,
                ));
            }
        }
    }

    let Some(gfx) = gpu_test::gfx() else {
        eprintln!("Live scale fixture skipped: no GPU back end");
        return;
    };
    let run = |live: bool| {
        let mut gpu = Renderer::new(gfx.clone(), Options::default()).unwrap();
        let edit = live.then(|| {
            wait(gpu.prepare_window_image(WindowImage {
                scale: 2,
                anisotropy: 1,
                msaa: 1,
                hud: None,
            }))
            .unwrap()
        });
        let trace = Rc::new(RefCell::new(Vec::new()));
        let mut m = guest();
        m.set_render_sink(
            RenderMode::Mirror,
            Observe {
                gpu,
                edit,
                field: WindowField::default(),
                trace: trace.clone(),
            },
        );
        m.detect_display_aspect();
        let step = |m: &mut Machine, count| {
            let limit = m.time + 10_000;
            while trace.borrow().len() < count {
                assert!(m.time < limit);
                assert_eq!(m.run(100), Stop::Budget);
            }
        };
        step(&mut m, 2);

        m.cpu.msr &= !(alchemii_runtime::ppc::MSR_IR | alchemii_runtime::ppc::MSR_DR);
        m.cpu.pc &= 0x1fff_ffff;
        // A new copy of the retained EFB must still use the launch image.
        registers(&mut m, &[(0x52, 1 << 14)]);
        let count = trace.borrow().len();
        step(&mut m, count + 1);
        assert!(!trace.borrow().last().unwrap().1);

        // A copy clears the displayed 16×1 footprint in all three components.
        registers(
            &mut m,
            &[
                (0x41, 24),
                (0x40, 0x13),
                (0x53, FILTER_CENTER),
                (0x4a, 15),
                (0x52, (1 << 14) | (1 << 11)),
                (0x52, 1 << 14),
            ],
        );
        let count = trace.borrow().len();
        step(&mut m, count + 3);
        assert_eq!(trace.borrow().last().unwrap().1, live);
        let results = trace.borrow().clone();
        (results, m.save_state().unwrap())
    };
    let (reference, reference_state) = run(false);
    let (live, live_state) = run(true);
    assert!(reference_state == live_state);
    assert!(
        reference
            .iter()
            .map(|row| &row.0)
            .eq(live.iter().map(|row| &row.0))
    );
    assert_eq!(
        live.last().unwrap().2[0],
        2 * reference.last().unwrap().2[0]
    );
}

#[test]
fn v2_copy_boundaries_preserve_guest_results_and_follow_texture_bytes() {
    use alchemii_gpu::{PresentationOptions, WidescreenHud};
    use alchemii_render::WindowField;

    type Fields = Rc<RefCell<Vec<(Frame, bool)>>>;
    struct Observe {
        gpu: Renderer,
        fields: Fields,
        field: WindowField,
        auto: bool,
    }

    impl Sink for Observe {
        fn submit(&mut self, command: Command) {
            if let Some(picture) = self.gpu.push_for_window(command, self.field) {
                let widened = picture.is_widened();
                let frame = self.gpu.capture(picture).unwrap();
                self.fields.borrow_mut().push((frame, widened));
            }
        }

        fn window_field(&mut self, field: WindowField) {
            self.field = field;
        }

        fn tracks_copy_dependencies(&self) -> bool {
            self.auto
        }

        fn samples_retained_textures(&self) -> bool {
            true
        }

        fn read_efb(&mut self, state: &alchemii_gx::State, pe: &[u16; 5], address: u32) -> u32 {
            self.gpu.read_efb_wait().unwrap().read(state, pe, address)
        }

        fn read_copy(
            &mut self,
            range: alchemii_render::Range,
        ) -> Option<alchemii_render::CopyPixels> {
            self.gpu.read_copy_wait(range)
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Consumer {
        Direct,
        Independent,
        NoSample,
        OrdinaryReplacement,
        OneByteLeft,
        IdenticalStores,
        Preload,
        Palette,
    }

    fn next_picture(machine: &mut Machine, fields: &Fields) -> (Vec<u8>, bool) {
        let previous = fields.borrow().len();
        let start = machine.time;
        while fields.borrow().len() == previous {
            assert!(machine.time - start < 20_000);
            assert_eq!(machine.run(200), Stop::Budget);
        }
        let fields = fields.borrow();
        let (frame, wide) = fields.last().unwrap();
        (frame.rgb.clone(), *wide)
    }

    // The boot fixture has a 16×1 VI field. The producer copies an 8×1 I8
    // rectangle after the main draw, then clears the complete XFB source.
    const TILE: u32 = 0x9200;
    const INDEX_IMAGE: u32 = 0x9400;
    const TMEM: u32 = 0x100;
    let Some(gfx) = gpu_test::gfx() else {
        return;
    };
    for exact in [false, true] {
        for consumer in [
            Consumer::Direct,
            Consumer::Independent,
            Consumer::NoSample,
            Consumer::OrdinaryReplacement,
            Consumer::OneByteLeft,
            Consumer::IdenticalStores,
            Consumer::Preload,
            Consumer::Palette,
        ] {
            let run = |auto| {
                let mut gpu = Renderer::new(gfx.clone(), Options::default()).unwrap();
                if auto {
                    wait(gpu.configure_widescreen(
                        WidescreenHud::Center,
                        PresentationOptions::default(),
                    ))
                    .unwrap();
                }
                let fields: Fields = Rc::default();
                let mut m = guest();
                m.set_render_sink(
                    if exact {
                        RenderMode::Mirror
                    } else {
                        RenderMode::External
                    },
                    Observe {
                        gpu,
                        fields: Rc::clone(&fields),
                        field: WindowField::default(),
                        auto,
                    },
                );
                m.detect_display_aspect();
                next_picture(&mut m, &fields);
                m.cpu.msr = 0;
                m.cpu.pc &= 0x1fff_ffff;

                let independent = matches!(consumer, Consumer::Independent);
                let height = if independent { 2 } else { 1 };
                let display = [
                    (0x49, 0),
                    (0x4a, 15 | ((height - 1) << 10)),
                    (0x4b, COPY_OUT >> 5),
                    (0x4d, 1),
                    (0x43, 1),
                    (0x41, 24),
                    (0x40, 31),
                    (0x51, 0xff_ffff),
                    (0x4e, 511),
                    (0x52, (1 << 14) | (1 << 11) | (1 << 10) | 3),
                ];
                registers(&mut m, &display);

                let perspective = |commands: &mut Vec<u8>| {
                    super::guest::xf(
                        commands,
                        0x1020,
                        &[1_f32, 0., 4. / 3., 0., 0., -0.5, 0.].map(f32::to_bits),
                    );
                };
                let triangle = [[-0.9, -0.7, -1.], [0.7, -0.7, -1.], [0., 0.7, -1.]];
                let mut commands = if independent {
                    let mut pass = projection(8, 1);
                    // RGB only: the pass leaves the defining clear's alpha and depth.
                    bp_commands(&mut pass, &[(0x40, 0), (0x41, 8)]);
                    draw_command(
                        &mut pass,
                        0x90,
                        &[[0., 0., -0.5], [8., 0., -0.5], [0., 1., -0.5]],
                        None,
                    );
                    pass
                } else {
                    let mut main = projection(16, height);
                    perspective(&mut main);
                    draw_command(&mut main, 0x90, &triangle, None);
                    main
                };
                bp_commands(
                    &mut commands,
                    &[
                        (0x43, 1),
                        (0x49, 0),
                        (0x4a, 7),
                        (0x4b, TILE >> 5),
                        (0x4d, 1),
                        (0x41, if independent { 8 } else { 24 }),
                        (0x40, if independent { 0 } else { 31 }),
                        (0x52, (1 << 4) | (1 << 11) | 3),
                    ],
                );
                if independent {
                    commands.extend(projection(16, height));
                    perspective(&mut commands);
                    draw_command(&mut commands, 0x90, &triangle, None);
                }
                bp_commands(&mut commands, &display);
                stream(&mut m, &commands);

                let first = next_picture(&mut m, &fields);
                let copy_bytes: Vec<_> = (0..32)
                    .map(|byte| get(&mut m, TILE + byte, 1) as u8)
                    .collect();
                let peek = get(&mut m, EFB, 4);
                let z = get(&mut m, DEPTH, 4);
                let first_xfb = get(&mut m, COPY_OUT, 4);
                match consumer {
                    Consumer::OrdinaryReplacement => m.write_physical(TILE, &[0x80; 32]).unwrap(),
                    Consumer::OneByteLeft | Consumer::IdenticalStores => {
                        let count = if matches!(consumer, Consumer::OneByteLeft) {
                            31
                        } else {
                            32
                        };
                        m.cpu.msr = alchemii_runtime::ppc::MSR_DR;
                        for (i, &byte) in copy_bytes[..count].iter().enumerate() {
                            let alias = if i % 2 == 0 { 0x8000_0000 } else { 0xc000_0000 };
                            put(&mut m, alias + TILE + i as u32, 1, byte.into());
                        }
                        m.cpu.msr = 0;
                    }
                    Consumer::Preload => {
                        registers(&mut m, &[(0x60, TILE >> 5), (0x61, TMEM), (0x63, 1)]);
                        m.write_physical(TILE, &[0xee; 32]).unwrap();
                    }
                    Consumer::Palette => {
                        m.write_physical(INDEX_IMAGE, &[0; 32]).unwrap();
                        registers(&mut m, &[(0x64, TILE >> 5), (0x65, 1 << 10)]);
                        m.write_physical(TILE, &[0xee; 32]).unwrap();
                    }
                    _ => {}
                }

                let mut commands = projection(16, height);
                perspective(&mut commands);
                if matches!(consumer, Consumer::NoSample) {
                    draw_command(&mut commands, 0x90, &triangle, None);
                } else {
                    texture_coordinates(&mut commands);
                    let palette = matches!(consumer, Consumer::Palette);
                    let preload = matches!(consumer, Consumer::Preload);
                    bp_commands(
                        &mut commands,
                        &[
                            (0x30, 7),
                            (0x31, 0),
                            (0x80, 0),
                            (0x88, if palette { 8 << 20 | 7 } else { 1 << 20 | 7 }),
                            (0x8c, if preload { 1 << 21 | TMEM } else { 0 }),
                            (0x94, if palette { INDEX_IMAGE >> 5 } else { TILE >> 5 }),
                            (0x98, 0),
                        ],
                    );
                    draw_command(
                        &mut commands,
                        0x90,
                        &triangle,
                        Some(&[[0., 0.], [1., 0.], [0.5, 1.]]),
                    );
                }
                bp_commands(&mut commands, &display);
                stream(&mut m, &commands);
                let second = next_picture(&mut m, &fields);
                let second_xfb = get(&mut m, COPY_OUT, 4);
                if auto {
                    assert!(first.1, "{consumer:?}, exact={exact}: producer");
                    assert_eq!(
                        second.1,
                        matches!(
                            consumer,
                            Consumer::NoSample
                                | Consumer::Independent
                                | Consumer::OrdinaryReplacement
                                | Consumer::IdenticalStores
                        ),
                        "{consumer:?}, exact={exact}: consumer"
                    );
                }
                (
                    copy_bytes,
                    first.0,
                    second.0,
                    [peek, z, first_xfb, second_xfb],
                )
            };
            assert_eq!(
                run(true),
                run(false),
                "{consumer:?}, exact={exact}: guest result"
            );
        }
    }
}

/// A logic operation works on the EFB's 24 bits, whichever 24-bit format wrote them: an RGB8
/// draw over RGBA6 pixels changes their alpha through its blue, and the other way round.
#[test]
fn logic_operations_change_the_bits_of_pixels_in_the_other_format() {
    struct Shared(Rc<RefCell<Renderer>>);
    impl Sink for Shared {
        fn submit(&mut self, command: Command) {
            self.0.borrow_mut().push(command);
        }
    }

    let Some(gpu) = renderer() else {
        println!("Logic operation comparison skipped: no GPU back end");
        return;
    };
    if !alchemii_gfx::Backend::caps(gpu.backend()).logic_op {
        println!("Logic operation comparison skipped: they are approximated");
        return;
    }
    let backend = gpu.backend().clone();
    let fill = |out: &mut Vec<u8>, format, mode, [r, g, b, a]: [u32; 4], width| {
        bp_commands(
            out,
            &[
                (0x43, format),
                (0x41, mode),
                (0xe2, r | a << 12),
                (0xe3, b | g << 12),
            ],
        );
        draw_command(out, 0x80, &rectangle(width, 8., -0.5), None);
    };
    for (stored, other) in [(1, 0), (0, 1), (1, 1), (0, 0)] {
        for operation in [1, 2, 4, 6, 7, 8, 9, 11, 13, 14] {
            let gpu = Renderer::new(backend.clone(), Options::default()).unwrap();
            let gpu = Rc::new(RefCell::new(gpu));
            let mut m = machine(Profile::GameCube);
            m.set_render_sink(RenderMode::Mirror, Shared(Rc::clone(&gpu)));
            fifo_setup(&mut m);
            let mut commands = projection(640, 528);
            bp_commands(&mut commands, &[(0xc0, 0x8_fff2), (0xc1, 0x8_ff90)]);
            fill(&mut commands, stored, 24, [0x35, 0xc6, 0x9a, 0x5c], 640.);
            // A patch in the other format beside it, which the operation leaves alone.
            bp_commands(&mut commands, &[(0x20, 300 << 12), (0x21, 639 << 12 | 527)]);
            fill(&mut commands, other, 24, [0xf0, 0x0f, 0x33, 0xcc], 640.);
            bp_commands(&mut commands, &[(0x20, 0), (0x21, 639 << 12 | 527)]);
            let mode = 24 | 2 | operation << 12;
            fill(&mut commands, other, mode, [0x5a, 0x1e, 0xe7, 0xb4], 8.);
            stream(&mut m, &commands);

            let pe = [0, 0, 0, 0, 2];
            let mut read = |format, x: u32| {
                registers(&mut m, &[(0x43, format)]);
                put(&mut m, PE + 8, 2, 2);
                let address = 4 << 12 | x << 2;
                let software = get(&mut m, 0x0800_0000 | address, 4) as u32;
                let snapshot = gpu.borrow_mut().read_efb_wait().unwrap();
                (software, snapshot.read_format(format, &pe, address))
            };
            let (software, hardware) = read(stored, 4);
            assert_eq!(
                format!("{hardware:08x}"),
                format!("{software:08x}"),
                "operation {operation} of format {other} on format {stored}"
            );
            let (software_beside, hardware_beside) = read(stored, 100);
            assert_eq!(hardware_beside, software_beside);
            if (stored, other, operation) == (1, 0, 7) {
                let word = 0x35_c6_9a_5cu32.to_be_bytes().map(|v| u32::from(v) >> 2);
                let word = word.into_iter().fold(0, |bits, v| bits << 6 | v) | 0x5a1ee7;
                let [r, g, b, a] = [18, 12, 6, 0].map(|at| {
                    let six = word >> at & 63;
                    (six << 2 | six >> 4) as u8
                });
                assert_eq!(software, u32::from_be_bytes([a, r, g, b]));
            }
        }
    }
}
