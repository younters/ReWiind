use super::*;
use alchemii_runtime::{
    AudioBlock, Controller, Frame,
    hw::{DSP, SI, VI},
};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, rc::Rc};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 48;
const ROW_BYTES: u32 = WIDTH * 2;
const CPU_XFB: u32 = 0xc000;

#[derive(Clone, Copy)]
enum Scene {
    Ortho,
    Perspective { ratio: f32, height: u32 },
    Cpu,
}

const STANDARD: Scene = Scene::Perspective {
    ratio: 4.0 / 3.0,
    height: HEIGHT,
};
const WIDE: Scene = Scene::Perspective {
    ratio: 16.0 / 9.0,
    height: HEIGHT,
};

fn copy_picture(m: &mut Machine, scene: Scene) {
    if let Scene::Cpu = scene {
        let yuyv = [82, 96, 160, 128].repeat((WIDTH * HEIGHT / 2) as usize);
        m.write_physical(CPU_XFB, &yuyv).unwrap();
        return;
    }

    let mut commands = projection(WIDTH, HEIGHT);
    let rgb = [
        [-0.6, -0.25, -1.0],
        [0.6, -0.25, -1.0],
        [0.6, 0.25, -1.0],
        [-0.6, 0.25, -1.0],
    ];
    let vertices = if let Scene::Perspective { ratio, height } = scene {
        guest::xf(&mut commands, 0x101b, &[(height as f32 / 2.0).to_bits()]);
        guest::xf(
            &mut commands,
            0x1020,
            &[1.0, 0.0, ratio, 0.0, 0.0, -0.5, 0.0].map(f32::to_bits),
        );
        rgb
    } else {
        rectangle(12.0, 24.0, -0.5)
    };
    draw_command(&mut commands, 0x80, &vertices, None);
    bp_commands(
        &mut commands,
        &[
            (0x40, 0x17),
            (0x41, 24),
            (0x49, 0),
            (0x4a, (WIDTH - 1) | ((HEIGHT - 1) << 10)),
            (0x4b, COPY_OUT >> 5),
            (0x4d, ROW_BYTES >> 5),
            (0x53, FILTER_CENTER),
            (0x52, (1 << 11) | (1 << 14)),
        ],
    );
    stream(m, &commands);
}

#[derive(Default)]
struct Trace {
    next_wide: bool,
    wide: Vec<bool>,
    frames: Vec<FieldDigest>,
    polls: Vec<(usize, u64, u64)>,
    audio: Vec<AudioBlock>,
}

#[derive(Clone, Default)]
struct Display(Rc<RefCell<Trace>>);

impl Host for Display {
    fn present(&mut self, frame: Frame) {
        let mut trace = self.0.borrow_mut();
        let wide = trace.next_wide;
        trace.wide.push(wide);
        trace.frames.push(frame_digest(&frame));
    }

    fn window_aspect(&mut self, wide: bool) {
        self.0.borrow_mut().next_wide = wide;
    }

    fn controller(&mut self, channel: usize, number: u64, time: u64) -> Option<Controller> {
        self.0.borrow_mut().polls.push((channel, number, time));
        Some(Controller::default())
    }

    fn audio(&mut self, block: AudioBlock) {
        self.0.borrow_mut().audio.push(block);
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub(super) struct FieldDigest {
    number: u64,
    time: u64,
    period: u64,
    size: [usize; 2],
    even: bool,
    interlaced: bool,
    pixels: [u8; 32],
}

pub(super) fn frame_digest(frame: &Frame) -> FieldDigest {
    FieldDigest {
        number: frame.number,
        time: frame.time,
        period: frame.field_cycles,
        size: [frame.width, frame.height],
        even: frame.even,
        interlaced: frame.interlaced,
        pixels: Sha256::digest(&frame.rgb).into(),
    }
}

pub(super) fn run(
    detect: impl Into<Option<bool>>,
    interlaced: bool,
    wii_preference: Option<bool>,
    install: impl FnOnce(&mut Machine),
) -> (Vec<bool>, Vec<u8>) {
    let detect = detect.into();
    let host = Display::default();
    let profile = if wii_preference.is_some() {
        Profile::Wii
    } else {
        Profile::GameCube
    };
    let mut m = machine(profile);
    m.attach_gamecube(HardwareConfig::default(), Vec::new(), None, host.clone());
    if let Some(widescreen) = wii_preference {
        m.initialize_wii_services(
            alchemii_runtime::wii::DiscInfo::extracted([0; 32], 0, 58),
            &Default::default(),
            &alchemii_wii::ConsoleSettings {
                widescreen,
                ..Default::default()
            },
        )
        .unwrap();
    }
    install(&mut m);
    if let Some(detect) = detect {
        m.set_display_aspect_detection(detect);
    }
    fifo_setup(&mut m);
    m.write_physical(0xe000, &[0x12, 0x34, 0x56, 0x78].repeat(8))
        .unwrap();
    put(&mut m, DSP + 0x32, 2, 0xe000);
    put(&mut m, DSP + 0x36, 2, 0x8001);
    put(&mut m, SI, 4, 0x0040_0300);
    put(&mut m, SI + 0x30, 4, 2 << 16 | 3 << 8 | 0xc0);
    put(&mut m, SI + 0x34, 4, 0x0800_0000);
    let height = HEIGHT / if interlaced { 2 } else { 1 };
    let stride = ROW_BYTES * if interlaced { 2 } else { 1 };
    let period =
        u64::from(3 + 2 * height + 2) * 5 * u64::from(Config::new(profile).core_hz / 13_500_000);
    put(&mut m, VI + 4, 4, 5);
    put(&mut m, VI + 0xc, 4, 0x0001_0001);
    put(&mut m, VI + 0x10, 4, 0x0001_0001);
    put(
        &mut m,
        VI + 0x48,
        2,
        u64::from(((WIDTH / 16) << 8) | (stride / 32)),
    );
    put(
        &mut m,
        VI,
        4,
        u64::from(((height << 4) | 1) << 16 | if interlaced { 3 } else { 7 }),
    );

    let scenes = [
        (Scene::Ortho, false),
        (WIDE, false), // A CPU write invalidates this copy before VI selects it.
        (STANDARD, false),
        (
            Scene::Perspective {
                ratio: 16.0 / 9.0,
                height: 36,
            },
            false,
        ),
        (WIDE, true),
        (Scene::Ortho, true),
        (Scene::Cpu, true),
        (STANDARD, false),
        (
            Scene::Perspective {
                ratio: 1.50,
                height: HEIGHT,
            },
            false,
        ),
        (Scene::Ortho, false),
    ];
    // Turned off, the console's own setting still counts.
    let shaped = detect.is_some_and(|on| on || wii_preference == Some(true));
    let mut aspects = Vec::new();
    let mut guest_observations = Vec::new();
    for (i, (scene, wide)) in scenes.into_iter().enumerate() {
        copy_picture(&mut m, scene);
        if i == 1 {
            m.write_physical(COPY_OUT, &[100; 4]).unwrap();
            m.write_physical(COPY_OUT + ROW_BYTES, &[100; 4]).unwrap();
        }
        let address = if matches!(scene, Scene::Cpu) {
            CPU_XFB
        } else {
            COPY_OUT
        };
        put(&mut m, VI + 0x1c, 4, address.into());
        put(&mut m, VI + 0x24, 4, u64::from(address + ROW_BYTES));

        let fields = if interlaced { 2 } else { 1 };
        for _ in 0..fields {
            aspects.push(shaped && (wide || i < 2 && wii_preference == Some(true)));
            let now = m.time;
            while m.time < now + period {
                let cycles = now + period - m.time;
                assert_eq!(m.run(cycles), Stop::Budget);
            }
        }
        guest_observations.push(get(&mut m, EFB, 4));
        guest_observations.push(get(&mut m, DEPTH, 4));
    }
    let trace = host.0.borrow();
    if !trace.frames.is_empty() {
        assert_eq!(trace.wide, aspects);
        assert!(!trace.polls.is_empty());
        assert!(!trace.audio.is_empty());
        for (i, frame) in trace.frames.iter().enumerate() {
            assert_eq!(frame.number, i as u64);
            assert_eq!(frame.size, [WIDTH as usize, height as usize]);
            assert_eq!(frame.even, i % 2 == 1);
            assert_eq!(frame.interlaced, interlaced);
        }
    }
    let mut evidence = serde_json::to_vec(&(
        &trace.frames,
        &trace.polls,
        &trace.audio,
        guest_observations,
    ))
    .unwrap();
    evidence.extend(Sha256::digest(m.save_state().unwrap()));
    (aspects, evidence)
}

#[test]
fn aspect_detection_keeps_software_scanout_and_guest_state_byte_identical() {
    for interlaced in [false, true] {
        assert_eq!(
            run(None, interlaced, None, |_| {}).1,
            run(true, interlaced, None, |_| {}).1
        );
    }
}

#[test]
fn wii_preference_yields_to_determined_aspects() {
    for widescreen in [false, true] {
        let without = run(None, false, Some(widescreen), |_| {}).1;
        assert_eq!(without, run(true, false, Some(widescreen), |_| {}).1);
        // The widescreen option off: a console set to 16:9 still has its shape, one set to 4:3
        // none that is wide.
        assert_eq!(without, run(false, false, Some(widescreen), |_| {}).1);
    }
}
