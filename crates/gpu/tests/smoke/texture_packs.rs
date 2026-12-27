//! Test-authored tiled images, palettes and GX draws for display enhancement §6.5.

use super::*;
use gpu_test::wait;
use alchemii_gpu::{PresentationOptions, texture_packs::Paths};
use alchemii_render::{Draw, Image, Palette};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

static NEXT_DIRECTORY: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let n = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("alchemii-pack-test-{}-{n}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn indexed_key(levels: &[Vec<u8>], entry_one: u8) -> String {
    // C4, 9 × 5, 3 levels. Only index 1 is in bounds in either base tile.
    // Mips use index 2 and absent index 4. Index 3 appears in base padding only.
    let mut input = b"AlchemiiTexture\x01\x08\x00\x09\x00\x05\x03".to_vec();
    for level in levels {
        input.extend(level);
    }
    input.extend([0, 0, 3, 0, 1, 1, 255, entry_one, 0, 2, 1, 255, 100, 0, 4, 0]);
    digest(&input)
}

fn intensity_key(byte: u8) -> String {
    let mut input = b"AlchemiiTexture\x01\x01\x00\x08\x00\x04\x01".to_vec();
    input.extend([byte; 32]);
    input.extend([255, 0, 0]);
    digest(&input)
}

fn png(path: &Path, size: [u32; 2], rgba: [u8; 4]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut encoder = png::Encoder::new(fs::File::create(path).unwrap(), size[0], size[1]);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_source_gamma(png::ScaledFloat::new(0.6));
    let mut writer = encoder.write_header().unwrap();
    writer
        .write_image_data(&rgba.repeat((size[0] * size[1]) as usize))
        .unwrap();
    writer.finish().unwrap();
}

fn adam7_png(path: &Path, [width, height]: [u32; 2], rgba: [u8; 4]) {
    use std::io::Write;

    let mut scanlines = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    for (x, y, horizontal, vertical) in [
        (0, 0, 8, 8),
        (4, 0, 8, 8),
        (0, 4, 4, 8),
        (2, 0, 4, 4),
        (0, 2, 2, 4),
        (1, 0, 2, 2),
        (0, 1, 1, 2),
    ] {
        let count = (x..width).step_by(horizontal).count();
        if count != 0 {
            for _ in (y..height).step_by(vertical) {
                scanlines.write_all(&[0]).unwrap();
                scanlines.write_all(&rgba.repeat(count)).unwrap();
            }
        }
    }
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = width.to_be_bytes().to_vec();
    header.extend(height.to_be_bytes());
    header.extend([8, 6, 0, 0, 1]);
    for (tag, bytes) in [
        (b"IHDR", header),
        (b"IDAT", scanlines.finish().unwrap()),
        (b"IEND", Vec::new()),
    ] {
        png.extend((bytes.len() as u32).to_be_bytes());
        let start = png.len();
        png.extend(tag);
        png.extend(bytes);
        png.extend(crc32fast::hash(&png[start..]).to_be_bytes());
    }
    fs::write(path, png).unwrap();
}

fn read_png(path: &Path) -> ([u32; 2], Vec<u8>) {
    let mut reader = png::Decoder::new(std::io::BufReader::new(fs::File::open(path).unwrap()))
        .read_info()
        .unwrap();
    assert!(!reader.info().interlaced);
    assert_eq!(reader.info().color_type, png::ColorType::Rgba);
    assert_eq!(reader.info().bit_depth, png::BitDepth::Eight);
    let mut bytes = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut bytes).unwrap();
    assert_eq!(info.buffer_size(), bytes.len());
    reader.finish().unwrap();
    ([info.width, info.height], bytes)
}

const RECT: Rect = Rect {
    x: 0,
    y: 0,
    width: 16,
    height: 4,
};
const XFB: Range = Range {
    address: 0x8000,
    bytes: 128,
    generation: 1000,
};

fn draw(image: Image, minified: bool) -> Command {
    draw_with_bp(image, minified, &[])
}

fn draw_with_bp(image: Image, minified: bool, bp: &[(u8, u32)]) -> Command {
    let [w, h] = image.size;
    let mut vertices = quad(0., 0., 16., 4.);
    for vertex in &mut vertices {
        vertex.textures[0][0] *= if minified { 4. } else { 0. };
        vertex.textures[0][1] = 0.;
    }
    let (mode, max) = if image.levels.len() > 1 {
        (1 << 5, 25)
    } else {
        (0, 0)
    };
    let mut registers = vec![
        (0x30, w - 1),
        (0x31, h - 1),
        (0x80, mode),
        (0x84, max << 8),
        (0x40, 1 | (7 << 1) | 16),
    ];
    registers.extend_from_slice(bp);
    Command::Draw(Box::new(Draw {
        state: scene_state(16, 4, &registers),
        primitive: Primitive::Quads,
        vertices,
        colours: [[0; 4]; 4],
        constants: [[0; 4]; 4],
        copy_dependencies: Vec::new(),
        images: [
            Some(Arc::new(image)),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ],
    }))
}

fn copy(range: Range, control: u32, rect: Rect, stride: u32) -> Command {
    Command::Copy(Box::new(Copy {
        pending_ram: false,
        state: scene_state(16, 4, &[]),
        control,
        rect,
        destination: range.address,
        stride,
        range: Some(range),
    }))
}

fn field(range: Range, height: usize, stride: u32) -> Command {
    Command::Present(Present {
        frame: Frame {
            number: 42,
            time: 1000,
            field_cycles: 500,
            width: 16,
            height,
            even: false,
            interlaced: height != 4,
            rgb: [1, 2, 3].repeat(16 * height),
        },
        range: Some(range),
        stride,
        yuyv: None,
        bands: Vec::new(),
    })
}

fn window_rgb(renderer: &mut Renderer, picture: &Picture) -> Vec<u8> {
    window_rgba(renderer, picture)
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect()
}

#[test]
fn texture_pack_is_used_in_the_widened_multisample_image() {
    let Some(mut enhanced) = super::gpu(3) else {
        eprintln!("Combined display fixture skipped: no GPU device");
        return;
    };
    let control = Renderer::new(
        enhanced.backend().clone(),
        Options {
            scale: 3,
            efb_readbacks: true,
        },
    )
    .unwrap();
    let fixture = Fixture::new();
    let pack = fixture.0.join("pack/v1");
    let dumps = fixture.0.join("dumps");
    let key = intensity_key(44);
    png(&pack.join(&key).join("0.png"), [16, 8], [12, 189, 53, 255]);
    enhanced.configure_texture_assets(Paths {
        pack: Some(pack),
        dumps: Some(dumps.clone()),
    });
    wait(enhanced.configure_widescreen(
        alchemii_gpu::WidescreenHud::Stretch,
        PresentationOptions {
            anisotropy: 16,
            msaa: 4,
            ..Default::default()
        },
    ))
    .unwrap();
    assert_eq!(enhanced.presentation_statistics().samples, 4);
    let mut runs = Runs {
        ordinary: enhanced,
        control,
    };
    runs.push(|| {
        draw_with_bp(
            Image {
                id: 1,
                size: [8, 4],
                format: 1,
                source: None,
                levels: vec![vec![44; 32]].into(),
                palette: None,
                key_mip: None,
                key_unavailable: false,
                retained_mips: None,
            },
            true,
            &[(0x80, 4 << 5)],
        )
    });
    runs.push(|| copy(XFB, 1 << 14, RECT, 32));
    let window = runs.push(|| field(XFB, 4, 32)).unwrap();
    assert_eq!(window, [12, 189, 53].repeat(64 * 12));
    assert_eq!(
        read_png(&dumps.join(key).join("0.png")),
        ([8, 4], [44; 4].repeat(32))
    );
}

struct Runs {
    ordinary: Renderer,
    control: Renderer,
}

impl Runs {
    fn push(&mut self, command: impl Fn() -> Command) -> Option<Vec<u8>> {
        let enhanced = self.ordinary.push(command());
        let control = self.control.push(command());
        match (enhanced, control) {
            (Some(enhanced), Some(control)) => {
                let window = window_rgb(&mut self.ordinary, &enhanced);
                let ordinary = self.ordinary.capture(enhanced).unwrap();
                let control = self.control.capture(control).unwrap();
                assert_eq!(ordinary.rgb, control.rgb);
                assert_eq!(
                    (
                        ordinary.number,
                        ordinary.time,
                        ordinary.field_cycles,
                        ordinary.even,
                        ordinary.interlaced
                    ),
                    (
                        control.number,
                        control.time,
                        control.field_cycles,
                        control.even,
                        control.interlaced
                    ),
                );
                Some(window)
            }
            (None, None) => None,
            _ => panic!("the enhancement changed field delivery"),
        }
    }

    fn draw_and_check(&mut self, command: impl Fn() -> Command, expected: [u8; 3]) {
        self.push(command);
        self.push(|| copy(XFB, 1 << 14, RECT, 32));
        let window = self.push(|| field(XFB, 4, 32)).unwrap();
        assert!(
            window
                .as_chunks::<3>()
                .0
                .iter()
                .all(|pixel| *pixel == expected),
            "wanted {expected:?}, got {:?}",
            &window[..12]
        );
    }
}

fn runs(scale: u32, pack: Option<PathBuf>, dumps: Option<PathBuf>) -> Option<Runs> {
    let mut ordinary = super::gpu(scale)?;
    let options = Options {
        scale,
        efb_readbacks: true,
    };
    let control = Renderer::new(ordinary.backend().clone(), options).unwrap();
    ordinary.configure_texture_assets(Paths { pack, dumps });
    wait(ordinary.configure_presentation(PresentationOptions::default())).unwrap();
    Some(Runs { ordinary, control })
}

#[test]
fn indexed_mip_pack_matches_by_content_and_dumps_original_levels() {
    let fixture = Fixture::new();
    let pack = fixture.0.join("pack/v1");
    let original = [
        vec![0x11; 32].into_iter().chain([0x13; 32]).collect(),
        vec![0x22; 32],
        vec![0x44; 32],
    ];
    let key = indexed_key(&original, 40);
    let mut base_key = b"AlchemiiTexture\x01\x08\x00\x09\x00\x05\x01".to_vec();
    base_key.extend(&original[0]);
    base_key.extend([0, 0, 1, 0, 1, 1, 255, 40]);
    png(
        &pack.join(digest(&base_key)).join("0.png"),
        [9, 5],
        [150, 33, 19, 255],
    );
    for (index, (size, colour)) in [
        ([18, 10], [25, 50, 70, 200]),
        ([9, 5], [10, 90, 45, 201]),
        ([4, 2], [55, 95, 135, 202]),
    ]
    .into_iter()
    .enumerate()
    {
        let path = pack.join(&key).join(format!("{index}.png"));
        if index == 1 {
            adam7_png(&path, size, colour);
        } else {
            png(&path, size, colour);
        }
    }
    let mut changed = original.clone();
    changed[2][31] ^= 1; // Change only partial-tile bytes, with no effect on decoded texels.
    let mut missing = changed.clone();
    missing[2][30] ^= 1;
    let incomplete = indexed_key(&changed, 40);
    png(
        &pack.join(&incomplete).join("0.png"),
        [18, 10],
        [255, 0, 0, 255],
    );
    let bad = indexed_key(&original, 75);
    png(&pack.join(&bad).join("0.png"), [18, 10], [255, 0, 0, 255]);
    png(&pack.join(&bad).join("1.png"), [8, 5], [255, 0, 0, 255]); // Invalid mip width.
    let image = |id: u64, levels: &[Vec<u8>], intensity| Image {
        id,
        size: [9, 5],
        format: 8,
        source: Some(Range {
            address: 0xa000 + 128 * id as u32,
            bytes: 64,
            generation: id,
        }),
        levels: levels.to_vec().into(),
        palette: Some(Palette {
            format: 0,
            bytes: vec![0, 0, 255, intensity, 255, 100],
        }),
        key_mip: None,
        key_unavailable: false,
        retained_mips: None,
    };
    for scale in [1, 3] {
        let dumps = fixture.0.join(format!("dumps-{scale}"));
        let Some(mut runs) = runs(scale, Some(pack.clone()), Some(dumps.clone())) else {
            eprintln!("Texture packs fixture skipped: no GPU device");
            return;
        };
        let log = Rc::new(RefCell::new(Vec::new()));
        let record = Rc::clone(&log);
        runs.ordinary
            .set_diagnostic(move |message| record.borrow_mut().push(message.to_owned()));
        runs.draw_and_check(|| draw(image(1, &original, 40), false), [25, 50, 70]);
        runs.draw_and_check(|| draw(image(2, &original, 40), true), [10, 90, 45]);
        // The same packet can be bound with a different keyed mip range.
        runs.draw_and_check(
            || draw_with_bp(image(2, &original, 40), false, &[(0x80, 0)]),
            [150, 33, 19],
        );
        runs.draw_and_check(|| draw(image(3, &changed, 40), false), [40; 3]);
        runs.draw_and_check(|| draw(image(9, &missing, 40), false), [40; 3]);
        runs.draw_and_check(|| draw(image(4, &original, 75), false), [75; 3]);
        runs.draw_and_check(|| draw(image(5, &original, 75), false), [75; 3]);
        runs.draw_and_check(|| draw(image(6, &original, 40), false), [25, 50, 70]);
        assert_eq!(log.borrow().len(), 2);
        assert!(log.borrow()[0].contains(&incomplete));
        assert!(log.borrow()[1].contains(&bad));
        let dumped = dumps.join(&key);
        assert_eq!(
            read_png(&dumped.join("0.png")),
            ([9, 5], [40, 40, 40, 255].repeat(45))
        );
        assert_eq!(
            read_png(&dumped.join("1.png")),
            ([4, 2], [100, 100, 100, 255].repeat(8))
        );
        assert_eq!(read_png(&dumped.join("2.png")), ([2, 1], vec![0; 8]));

        // A complete dump entry can be used directly as another program's pack.
        let copied_pack = fixture.0.join(format!("copied-pack-{scale}"));
        let other_dumps = fixture.0.join(format!("other-game-{scale}"));
        fs::create_dir_all(copied_pack.join(&key)).unwrap();
        for level in 0..3 {
            let file = format!("{level}.png");
            fs::copy(dumped.join(&file), copied_pack.join(&key).join(file)).unwrap();
        }
        let mut rerun = self::runs(scale, Some(copied_pack), Some(other_dumps.clone())).unwrap();
        rerun.draw_and_check(|| draw(image(7, &original, 40), true), [100; 3]);
        assert_eq!(
            read_png(&other_dumps.join(&key).join("1.png")),
            read_png(&dumped.join("1.png"))
        );

        let sentinel = dumped.join("0.png");
        fs::write(&sentinel, b"existing file").unwrap();
        let mut dumps_again = self::runs(scale, None, Some(dumps)).unwrap();
        dumps_again.push(|| draw(image(8, &original, 40), false));
        assert_eq!(fs::read(sentinel).unwrap(), b"existing file");
    }
}

#[test]
fn texture_copy_and_efb_reads_use_the_ordinary_image() {
    let fixture = Fixture::new();
    let key = intensity_key(44);
    let pack = fixture.0.join("pack/v1");
    let dumps = fixture.0.join("dumps");
    png(&pack.join(key).join("0.png"), [16, 8], [12, 189, 53, 128]);
    let stale_key = intensity_key(19);
    png(
        &pack.join(&stale_key).join("0.png"),
        [16, 8],
        [78, 16, 24, 255],
    );
    let Some(mut runs) = runs(1, Some(pack), Some(dumps.clone())) else {
        return;
    };
    let source = Range {
        address: 0xa000,
        bytes: 32,
        generation: 1,
    };
    let image = |id, generation, byte| Image {
        id,
        size: [8, 4],
        format: 1,
        source: Some(Range {
            generation,
            ..source
        }),
        levels: vec![vec![byte; 32]].into(),
        palette: None,
        key_mip: None,
        key_unavailable: false,
        retained_mips: None,
    };
    runs.draw_and_check(|| draw(image(1, 1, 44), false), [12, 189, 53]);
    let state = scene_state(16, 4, &[]);
    for address in [0, 1 << 22] {
        let pe = [0, 0, 0, 0, 2];
        let read = |r: &mut Renderer| r.read_efb_wait().unwrap().read(&state, &pe, address);
        assert_eq!(read(&mut runs.ordinary), read(&mut runs.control));
    }
    let retained = Range {
        generation: 2,
        ..source
    };
    runs.push(|| copy(retained, 1 << 4, Rect { width: 8, ..RECT }, 32));
    let read = |r: &mut Renderer| r.read_copy_wait(retained).unwrap().rgba;
    assert_eq!(read(&mut runs.ordinary), read(&mut runs.control));
    assert_eq!(read(&mut runs.ordinary), [44; 4].repeat(32));
    runs.draw_and_check(|| draw(image(2, 2, 19), false), [44; 3]);
    assert!(!dumps.join(stale_key).exists());

    runs.draw_and_check(|| draw(image(3, 3, 44), false), [12, 189, 53]);
    let interlaced = Range {
        address: XFB.address + 32,
        bytes: 96,
        ..XFB
    };
    assert_eq!(
        runs.push(|| field(interlaced, 2, 64)).unwrap(),
        [12, 189, 53].repeat(32)
    );
    let cpu_written = Range {
        generation: XFB.generation + 1,
        ..XFB
    };
    assert_eq!(
        runs.push(|| field(cpu_written, 4, 32)).unwrap(),
        [1, 2, 3].repeat(64)
    );

    // Both stages use map 0, but the bump input still samples its original alpha.
    runs.draw_and_check(
        || {
            draw_with_bp(
                image(4, 4, 44),
                false,
                &[
                    (0, (1 << 16) | (1 << 10)),
                    (0x28, 64 | ((5 << 7) << 12)),
                    (0x11, 1 << 7),
                    (0xc2, 0x8_fffa),
                    (0xc3, 0x8_ff80),
                ],
            )
        },
        [40; 3],
    );

    // The replacement alpha is 128, but Z texture reads the original alpha of 44.
    // The subsequent fragment at Z=64 fails the less-than test.
    runs.push(|| draw_with_bp(image(5, 5, 44), false, &[(0xf5, 2 << 2)]));
    runs.draw_and_check(
        || {
            draw_with_bp(
                image(6, 6, 64),
                false,
                &[(0xf5, 2 << 2), (0x40, 1 | (1 << 1) | 16)],
            )
        },
        [12, 189, 53],
    );

    // The direct colour alpha may still change coverage in the window.
    runs.push(|| {
        Command::Clear(Clear {
            rect: RECT,
            colour: [0; 4],
            colour_mask: true,
            alpha_mask: true,
            depth: Some(0),
            format: 0,
        })
    });
    runs.draw_and_check(
        || {
            draw_with_bp(
                image(7, 7, 44),
                false,
                &[(0xf3, (4 << 16) | (7 << 19) | 100)],
            )
        },
        [12, 189, 53],
    );
}
