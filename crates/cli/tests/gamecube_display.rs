#![cfg_attr(test, allow(clippy::unwrap_used))]

#[allow(dead_code)]
mod common;

use common::{
    DOL_OFFSET, Scratch, branch, d, disc_read, fixture_with_data_address, load_word, put,
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

const FRAME_BUFFER: u32 = 0x0010_0000;
const IMAGE_BUFFER: u32 = 0x0000_4000;
const WIDTH: usize = 640;
const IMAGE_Y: usize = 40;
const IMAGE_LINES: usize = 64;
const BACKGROUND: [u8; 4] = [40, 128, 45, 128];
const STICK: [u8; 4] = [64, 128, 200, 200];
const IMAGE: [u8; 32] = [
    100, 100, 110, 190, 120, 94, 130, 180, 140, 88, 150, 170, 160, 82, 170, 160, 180, 100, 190,
    150, 200, 110, 210, 140, 220, 116, 230, 130, 240, 122, 250, 120,
];

#[derive(Clone, Copy)]
struct Mode {
    name: &'static str,
    height: usize,
    equ: u32,
    hlw: u32,
    prb: [u32; 2],
    psb: [u32; 2],
}

const MODES: [Mode; 2] = [
    Mode {
        name: "ntsc",
        height: 240,
        equ: 6,
        hlw: 429,
        prb: [24, 25],
        psb: [3, 2],
    },
    Mode {
        name: "pal",
        height: 287,
        equ: 5,
        hlw: 432,
        prb: [35, 36],
        psb: [1, 0],
    },
];

fn set_register(code: &mut Vec<u32>, base: u32, offset: i32, data: u32) {
    load_word(code, 3, data);
    code.push(d(36, 3, base, offset));
}

fn conditional(code: &mut Vec<u32>, to: usize, options: u32) {
    let displacement = ((to as i32 - code.len() as i32) * 4) as u32 & 0xfffc;
    code.push(0x4002_0000 | options << 21 | displacement);
}

fn rotate_mask(source: u32, dest: u32, shift: u32, begin: u32, end: u32) -> u32 {
    21 << 26 | source << 21 | dest << 16 | shift << 11 | begin << 6 | end << 1
}

fn program(mode: Mode, disc_offset: u32) -> Vec<u32> {
    let mut code = Vec::new();
    disc_read(&mut code, disc_offset, IMAGE_BUFFER, IMAGE.len() as u32);

    // EXI channel 0, device 1 writes the debug UART address followed by "2a\r".
    load_word(&mut code, 7, 0xcc00_6800);
    set_register(&mut code, 7, 0, 0x100);
    set_register(&mut code, 7, 0x10, 0xa001_0000);
    set_register(&mut code, 7, 0x0c, 0x35);
    set_register(&mut code, 7, 0x10, 0x3261_0d00);
    set_register(&mut code, 7, 0x0c, 0x25);

    load_word(&mut code, 7, 0xcc00_6400);
    set_register(&mut code, 7, 0, 0x0040_0300);
    set_register(&mut code, 7, 0x30, 0x180);

    load_word(&mut code, 6, 0xcc00_3000);
    set_register(&mut code, 6, 4, 1 << 8);
    load_word(&mut code, 6, 0xcc00_2000);
    set_register(&mut code, 6, 0x04, mode.hlw);
    for i in 0..2 {
        set_register(
            &mut code,
            6,
            0x0c + 4 * i as i32,
            mode.psb[i] << 16 | mode.prb[i],
        );
    }
    set_register(&mut code, 6, 0x1c, FRAME_BUFFER);
    set_register(&mut code, 6, 0x24, FRAME_BUFFER);
    set_register(&mut code, 6, 0x48, 0x2828_0000);
    // At the start of each field, PI delivers a VI comparison interrupt.
    let odd_halves = 3 * mode.equ + 2 * mode.height as u32 + mode.prb[0] + mode.psb[0];
    load_word(&mut code, 24, 0x1001_0001);
    load_word(
        &mut code,
        25,
        0x1000_0000 | ((1 + odd_halves / 2) << 16) | (1 + (odd_halves % 2) * mode.hlw),
    );
    code.extend([d(36, 24, 6, 0x30), d(36, 25, 6, 0x34)]);
    // Direct boot starts DEC at zero, so its first wrap has already made it pending.
    // Give that initial exception an rfi handler before unmasking interrupts.
    load_word(&mut code, 3, 0x4c00_0064);
    code.extend([d(15, 4, 0, 0x8000), d(36, 3, 4, 0x900)]);
    load_word(&mut code, 3, 0x7fff_ffff);
    code.push(common::mtspr(3, 22)); // postpone the boot decrementer before setting EE
    load_word(&mut code, 3, 0x0000_a032); // retain direct-boot MSR, additionally set EE
    code.push(common::x(3, 0, 0, 146, false)); // mtmsr r3
    let timing = (mode.height as u32 * 16 + mode.equ) << 16;
    let format = u32::from(mode.name == "pal") << 8;
    set_register(&mut code, 6, 0x00, timing | format | 3);

    let wait = code.len();
    code.push(d(11, 0, 31, 0));
    conditional(&mut code, wait, 12); // beq: IRQ handler has yet to post the field
    code.push(d(14, 31, 0, 0));

    load_word(&mut code, 4, 0x8000_0000 | FRAME_BUFFER);
    load_word(&mut code, 5, u32::from_be_bytes(BACKGROUND));
    load_word(&mut code, 3, (WIDTH * mode.height / 2) as u32);
    code.push(common::mtspr(3, 9));
    code.push(d(14, 4, 4, -4));
    let fill = code.len();
    code.push(d(37, 5, 4, 4)); // stwu fills each group of two background pixels
    conditional(&mut code, fill, 16); // bdnz

    code.extend([
        d(32, 18, 7, 4), // stick X in bits 8–15
        d(32, 0, 7, 8),  // acknowledge the other half of the poll
        rotate_mask(18, 18, 24, 24, 31),
        rotate_mask(18, 18, 2, 0, 29), // two pixels, four bytes per stick unit
    ]);
    load_word(
        &mut code,
        4,
        (0x8000_0000 | FRAME_BUFFER) + (IMAGE_Y * WIDTH * 2) as u32,
    );
    code.push(common::x(4, 4, 18, 266, false));
    load_word(&mut code, 5, 0x8000_0000 | IMAGE_BUFFER);
    for i in 0..8 {
        code.push(d(32, i + 8, 5, (i * 4) as i32));
    }
    code.push(d(14, 3, 0, IMAGE_LINES as i32));
    code.push(common::mtspr(3, 9));
    let draw = code.len();
    for i in 0..8 {
        code.push(d(36, i + 8, 4, (i * 4) as i32));
    }
    code.push(d(14, 4, 4, (WIDTH * 2) as i32));
    conditional(&mut code, draw, 16);
    code.push(branch(code.len(), wait, false));
    code
}

fn generate(root: &Path, mode: Mode) {
    fs::create_dir_all(root).unwrap();
    // The external exception runs in real mode and only uses reserved r30 and r31.
    let handler = [
        d(15, 30, 0, 0x0c00),
        d(36, 24, 30, 0x2030),
        d(36, 25, 30, 0x2034),
        d(14, 31, 0, 1),
        0x4c00_0064, // rfi
    ];
    let bytes: Vec<_> = handler
        .into_iter()
        .chain([0x8000_0500])
        .flat_map(u32::to_be_bytes)
        .collect();
    let offset =
        fixture_with_data_address(root, &program(mode, 0), &bytes, 0x8000_0500).payload_offset;
    let mut image =
        fixture_with_data_address(root, &program(mode, offset as u32), &bytes, 0x8000_0500).iso;
    let fst = u32::from_be_bytes(image[0x424..0x428].try_into().unwrap()) as usize;
    put(&mut image, fst + 44, IMAGE.len() as u32);
    // Mark the vector section itself as executable. A data pointer seeds its discovery.
    let dol_data_offset = u32::from_be_bytes(
        image[DOL_OFFSET + 0x1c..DOL_OFFSET + 0x20]
            .try_into()
            .unwrap(),
    );
    for (offset, word) in [
        (0x04, dol_data_offset),
        (0x4c, 0x8000_0500),
        (0x94, 20),
        (0x1c, dol_data_offset + 20),
        (0x64, 0x8000_3000),
        (0xac, 4),
    ] {
        put(&mut image, DOL_OFFSET + offset, word);
    }
    image.truncate(offset);
    image.extend(IMAGE);
    fs::write(root.join("disc.iso"), image).unwrap();
    fs::write(
        root.join("input.txt"),
        "0 0 - 64 128 128 128 0 0\n1 0 A 128 128 128 128 0 0\n2 0 - 200 128 128 128 0 0\n",
    )
    .unwrap();
}

fn checked(command: &mut Command) -> Output {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "command {command:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn expected_rgb(mode: Mode, stick: u8) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(WIDTH * mode.height * 3);
    let image_x = usize::from(stick) * 2;
    for y in 0..mode.height {
        for x in 0..WIDTH {
            let pair = if (IMAGE_Y..IMAGE_Y + IMAGE_LINES).contains(&y)
                && (image_x..image_x + 16).contains(&x)
            {
                let index = (x - image_x) / 2 * 4;
                &IMAGE[index..index + 4]
            } else {
                &BACKGROUND
            };
            let y = i32::from(pair[(x % 2) * 2]);
            let blue = i32::from(pair[1]);
            let red = i32::from(pair[3]);
            // Expand the studio-range formula independently from the implementation.
            let components = [
                (298 * y + 409 * red - 56_992) >> 8,
                (298 * y - 100 * blue - 208 * red + 34_784) >> 8,
                (298 * y + 516 * blue - 70_688) >> 8,
            ];
            rgb.extend(components.map(|value| value.clamp(0, 255) as u8));
        }
    }
    rgb
}

fn hash(rgb: &[u8]) -> String {
    Sha256::digest(rgb)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn draws_scripted_ntsc_and_pal_fields_through_the_build_pipeline() {
    let scratch = Scratch::new();
    for mode in MODES {
        let root = scratch.path().join(mode.name);
        generate(&root, mode);
        let disc = root.join("disc.iso");
        let out = root.join("out");
        checked(
            common::alchemii()
                .arg("build")
                .arg(&disc)
                .args(["--out"])
                .arg(&out)
                .arg("--storage")
                .arg(out.with_extension("library"))
                .args(["--cycles", "32"]),
        );
        let execute = |name: &str, extra: &[&str]| {
            let result = root.join(name);
            let output = checked(
                Command::new(out.join("alchemii-game"))
                    .arg(&disc)
                    .args(["--headless", "--input"])
                    .arg(root.join("input.txt"))
                    .args(["--frames", "4", "--max-cycles", "60000000", "--result"])
                    .arg(&result)
                    .arg("--stats")
                    .args(extra),
            );
            assert_eq!(output.stdout, b"2a\n");
            let status = String::from_utf8(output.stderr).unwrap();
            let count = |field: &str| {
                status
                    .split_ascii_whitespace()
                    .find_map(|word| word.strip_prefix(field))
                    .unwrap()
                    .parse::<u64>()
                    .unwrap()
            };
            if extra.contains(&"--fallback") {
                assert_eq!(count("translated="), 0);
                assert!(count("fallback=") > 1_000);
            } else {
                assert!(count("translated=") > 1_000);
            }
            fs::read(result).unwrap()
        };
        let png_dir = root.join("png");
        let native = execute("native.json", &["--png", png_dir.to_str().unwrap(), "1"]);
        assert_eq!(native, execute("repeat.json", &[]));
        assert_eq!(native, execute("fallback.json", &["--fallback"]));
        let captures: Vec<serde_json::Value> = serde_json::from_slice(&native).unwrap();
        assert_eq!(captures.len(), STICK.len());
        let first = captures[0]["time"].as_u64().unwrap();
        let [even_blank, odd_blank] = mode.psb;
        let half_cycles = 36 * u64::from(mode.hlw);
        let field_cycles = half_cycles
            * (3 * u64::from(mode.equ)
                + 2 * mode.height as u64
                + u64::from(mode.prb[0] + even_blank));
        for (i, (frame, stick)) in captures.iter().zip(STICK).enumerate() {
            let correction = if i % 2 == 0 {
                0
            } else {
                half_cycles * u64::from(even_blank - odd_blank)
            };
            assert_eq!(frame["number"], i);
            assert_eq!(frame["time"], first + i as u64 * field_cycles + correction);
            assert_eq!(
                frame["sha256"],
                hash(&expected_rgb(mode, stick)),
                "{} field {i}",
                mode.name
            );
        }
        let png = fs::read(png_dir.join("field-000001.png")).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[16..20], &(WIDTH as u32).to_be_bytes());
        assert_eq!(&png[20..24], &(mode.height as u32).to_be_bytes());

        let whole_dir = root.join("whole");
        let whole = execute(
            "whole.json",
            &["--png-frames", whole_dir.to_str().unwrap(), "0,1,2"],
        );
        let whole: Vec<serde_json::Value> = serde_json::from_slice(&whole).unwrap();
        assert!(!whole_dir.join("frame-000000.png").exists());
        assert_eq!(whole[0], captures[0]);
        let bottom = expected_rgb(mode, STICK[1]);
        for i in [1, 2] {
            let top = expected_rgb(mode, STICK[i & !1]);
            let expected: Vec<_> = top
                .as_chunks::<{ WIDTH * 3 }>()
                .0
                .iter()
                .zip(bottom.as_chunks::<{ WIDTH * 3 }>().0)
                .flat_map(|(top, bottom)| top.iter().chain(bottom).copied())
                .collect();
            assert_eq!(whole[i]["frame_sha256"], hash(&expected));
            assert_eq!(whole[i]["sha256"], captures[i]["sha256"]);
            let png = fs::read(whole_dir.join(format!("frame-{i:06}.png"))).unwrap();
            assert_eq!(&png[16..20], &(WIDTH as u32).to_be_bytes());
            assert_eq!(&png[20..24], &((mode.height * 2) as u32).to_be_bytes());
        }
    }
}

#[test]
#[ignore = "writes the synthetic program for manual desktop acceptance"]
fn write_desktop_fixture() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/phase2a-desktop");
    generate(&root, MODES[0]);
}

#[test]
fn display_defaults_gamecube_guest() {
    let scratch = Scratch::new();
    let root = scratch.path();
    let disc = root.join("display.iso");
    let out = root.join("out");
    let mut code = Vec::new();
    load_word(&mut code, 6, 0xcc00_2000);
    code.push(d(40, 9, 6, 0x6e)); // VI cable status
    load_word(&mut code, 7, 0xcc00_6800);
    set_register(&mut code, 7, 0, 0x104); // Select the EXI configuration memory.
    set_register(&mut code, 7, 0x10, 0x2000_0100);
    set_register(&mut code, 7, 0x0c, 0x35);
    set_register(&mut code, 7, 4, 0x8020);
    set_register(&mut code, 7, 8, 64);
    set_register(&mut code, 7, 0x0c, 3);
    load_word(&mut code, 8, 0x8000_8020);
    // Only the flags byte is nonzero in the range covered by these checksums.
    code.extend([d(34, 10, 8, 0x13), d(40, 11, 8, 0), d(40, 12, 8, 2)]);
    code.push(common::x(0, 10, 11, 0, false)); // cmpw
    let bad_sum = code.len();
    code.push(0);
    code.push(common::x(11, 11, 12, 266, false)); // add
    load_word(&mut code, 12, 0xfffc);
    code.push(common::x(0, 11, 12, 0, false));
    let bad_inverse = code.len();
    code.push(0);
    set_register(&mut code, 6, 0, 4);
    set_register(&mut code, 6, 0, 0); // The play report retains evidence of the earlier write.
    code.push(rotate_mask(9, 9, 8, 0, 23));
    code.push(common::x(9, 3, 10, 444, false)); // or
    common::finish_display_probe(&mut code);
    let failed = code.len();
    code.push(d(14, 3, 0, -1));
    common::finish_display_probe(&mut code);
    for at in [bad_sum, bad_inverse] {
        code[at] = 0x4082_0000 | ((failed - at) as u32 * 4);
    }
    fs::write(&disc, common::fixture(root, &code, &[]).iso).unwrap();
    checked(
        common::alchemii()
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(out.with_extension("library"))
            .arg("--no-translate"),
    );
    let config = root.join("config.json");
    let report = root.join("report.json");
    for (mode, hardware, cable, progressive, video) in [
        (None, serde_json::json!({}), 0, false, 0),
        (Some("--fast"), serde_json::json!({}), 0, false, 0),
        (Some("--fast=audio"), serde_json::json!({}), 0, false, 0),
        (Some("--play"), serde_json::json!({}), 1, true, 0),
        (
            Some("--fast=play"),
            serde_json::json!({"video_mode": 1}),
            1,
            true,
            1,
        ),
        (
            Some("--play"),
            serde_json::json!({"cable_type": 0}),
            0,
            true,
            0,
        ),
        (
            Some("--play"),
            serde_json::json!({"progressive": false}),
            1,
            false,
            0,
        ),
        (
            None,
            serde_json::json!({"cable_type": 1, "progressive": true}),
            1,
            true,
            0,
        ),
    ] {
        fs::write(
            &config,
            serde_json::json!({"hardware": hardware}).to_string(),
        )
        .unwrap();
        let output = checked(
            Command::new(out.join("alchemii-game"))
                .arg(&disc)
                .args([
                    "--headless",
                    "--guest-result",
                    "--max-cycles",
                    "2000000",
                    "--config",
                ])
                .arg(&config)
                .arg("--report")
                .arg(&report)
                .args(mode),
        );
        let expected = (cable << 8) | (u32::from(progressive) << 7) | 4 | video;
        assert!(String::from_utf8_lossy(&output.stdout).contains(&format!("result={expected} ")));
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        if matches!(mode, Some("--play" | "--fast=play")) {
            assert_eq!(
                report["play_display"],
                serde_json::json!({"cable_type": cable, "progressive": progressive}),
            );
            assert_eq!(report["vi_non_interlaced_written"], true);
        } else {
            assert!(report.get("play_display").is_none());
            assert!(report.get("vi_non_interlaced_written").is_none());
        }
    }
    common::display_shell_probes(root, &disc, 4, 0x184);
}

#[test]
fn card_file_persists_between_generated_executable_processes() {
    let scratch = Scratch::new();
    let root = scratch.path();
    let disc = root.join("card.iso");
    let out = root.join("out");
    let card = root.join("card.raw");
    let mut code = Vec::new();
    load_word(&mut code, 7, 0xcc00_6800);
    set_register(&mut code, 7, 0, 0x80);
    for byte in [0x52u32, 0, 0x50, 0, 0, 0, 0, 0, 0] {
        set_register(&mut code, 7, 0x10, byte << 24);
        set_register(&mut code, 7, 0xc, 5);
    }
    set_register(&mut code, 7, 0xc, 1);
    code.push(d(32, 8, 7, 0x10)); // Save the previous byte for the exit value.
    set_register(&mut code, 7, 0, 0);
    set_register(&mut code, 7, 0, 0x80);
    for byte in [0xf2u32, 0, 0x50, 0, 0, 0x55] {
        set_register(&mut code, 7, 0x10, byte << 24);
        set_register(&mut code, 7, 0xc, 5);
    }
    set_register(&mut code, 7, 0, 0);
    code.push(d(14, 4, 0, 4000));
    code.push(common::mtspr(4, 9));
    code.push(0x4200_0000); // bdnz .
    code.push(d(24, 8, 3, 0));
    code.push(0x4800_0c02); // ba 0xc00
    fs::write(&disc, common::fixture(root, &code, &[]).iso).unwrap();
    checked(
        common::alchemii()
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(out.with_extension("library"))
            .args(["--cycles", "200", "--no-translate"]),
    );

    checked(
        common::alchemii()
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(out.with_extension("library"))
            .args(["--cycles", "200", "--fast-float"]),
    );
    let run = |fast: bool| {
        let mut cmd = Command::new(out.join(if fast {
            "fast-float/alchemii-game"
        } else {
            "alchemii-game"
        }));
        cmd.arg(&disc);
        if fast {
            cmd.arg("--fast=depth,dsp,idle");
        }
        checked(cmd.arg("--card-a").arg(&card).args([
            "--card-a-blocks",
            "59",
            "--guest-result",
            "--max-cycles",
            "2000000",
        ]))
    };
    assert!(String::from_utf8_lossy(&run(false).stdout).contains("result=4278190080 "));
    assert!(String::from_utf8_lossy(&run(false).stdout).contains("result=1426063360 "));
    fs::remove_file(&card).unwrap();
    assert!(String::from_utf8_lossy(&run(true).stdout).contains("result=4278190080 "));
    let image = fs::read(&card).unwrap();
    assert_eq!(image.len(), 0x80000);
    assert_eq!(image[0xa000], 0x55);
    let interrupted = root.join(".alchemii-pending-interrupted");
    fs::write(&interrupted, b"partial replacement").unwrap();
    let before = fs::metadata(&card).unwrap().modified().unwrap();
    assert!(String::from_utf8_lossy(&run(false).stdout).contains("result=1426063360 "));
    assert_eq!(fs::read(&card).unwrap(), image);
    assert_eq!(fs::metadata(&card).unwrap().modified().unwrap(), before);

    fs::remove_file(&card).unwrap();
    for selection in ["--play", "--fast=play"] {
        let mut expected_options = vec!["play-audio", "play-mem", "transform"];
        if cfg!(all(
            target_arch = "aarch64",
            any(target_os = "linux", target_os = "macos")
        )) {
            expected_options.push("jit");
        }
        expected_options.extend(["loose-copy-loads", "leaf-depth", "quiet-nan-widen"]);
        let report = root.join("play-report.json");
        let mut command = common::alchemii();
        command
            .arg("run")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .args(["--cycles", "200", selection]);
        checked(
            command
                .args(["--", "--storage"])
                .arg(out.with_extension("library"))
                .arg("--card-a")
                .arg(&card)
                .args([
                    "--card-a-blocks",
                    "59",
                    "--guest-result",
                    "--max-cycles",
                    "2000000",
                    "--report",
                ])
                .arg(&report),
        );
        let report: serde_json::Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        assert_eq!(report["fast"]["play"], true);
        assert_eq!(report["fast"]["float"], true);
        assert_eq!(
            report["fast"]["options_selected"],
            serde_json::json!(expected_options),
        );
        assert_eq!(fs::read(&card).unwrap(), image);
    }
    assert!(String::from_utf8_lossy(&run(false).stdout).contains("result=1426063360 "));
}

#[test]
#[ignore = "requires offline wasm32 toolchain and Node; optionally set ALCHEMII_WEB_FIXTURE to retain artifacts"]
fn browser_machine_matches_native_capture() {
    let scratch = Scratch::new();
    let root = std::env::var_os("ALCHEMII_WEB_FIXTURE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| scratch.path().join("web"));
    generate(&root, MODES[0]);
    let disc = root.join("disc.iso");
    let native = root.join("native");
    let web = root.join("site");
    let cli = env!("CARGO_BIN_EXE_alchemii");
    for (out, target) in [(&native, None), (&web, Some("web"))] {
        let mut command = Command::new(cli);
        command
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(out)
            .arg("--storage")
            .arg(root.join("library"));
        if let Some(target) = target {
            command.args(["--target", target]);
        }
        checked(&mut command);
    }
    let prefix = |kind: &str| root.join(format!("native-{kind}.json"));
    checked(
        Command::new(native.join("alchemii-game"))
            .arg(&disc)
            .args(["--frames", "6", "--frame-hashes", "--input"])
            .arg(root.join("input.txt"))
            .arg("--result")
            .arg(prefix("frames"))
            .arg("--audio")
            .arg(prefix("audio"))
            .arg("--report")
            .arg(prefix("report")),
    );
    checked(
        Command::new("node")
            .arg(web.join("node-check.mjs"))
            .arg(&disc)
            .arg(root.join("node"))
            .args(["--frames", "6", "--input"])
            .arg(root.join("input.txt")),
    );
    for kind in ["frames", "audio", "report"] {
        let actual = fs::read(root.join(format!("node-{kind}.json"))).unwrap();
        let expected = fs::read(prefix(kind)).unwrap();
        assert!(
            actual == expected,
            "{kind} differs between native and Node ({} vs {} bytes)",
            expected.len(),
            actual.len()
        );
    }
    assert!(web.join("index.html").is_file());
    assert!(!web.join("generated").exists());
    assert!(!web.join(".cache").exists());
}

#[test]
fn browser_display_form_offers_supported_choices_and_keeps_overrides_with_the_disc() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("Display form check skipped: Node is unavailable");
        return;
    }
    let tests = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    checked(
        Command::new("node")
            .arg(tests.join("tests/web/display-settings-check.mjs"))
            .arg(tests.join("web/display-settings.mjs")),
    );
}

#[test]
fn browser_swing_follower_meets_the_expected_scale() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("Motion check skipped: Node is unavailable");
        return;
    }
    let crate_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    checked(
        Command::new("node")
            .arg(crate_dir.join("tests/web/motion-check.mjs"))
            .arg(crate_dir.join("web")),
    );
}

#[test]
#[ignore = "requires offline wasm32 toolchain and Node"]
fn browser_webhid_remote_and_input_recording_replay() {
    let scratch = Scratch::new();
    let root = scratch.path().join("web-input");
    generate(&root, MODES[0]);
    let disc = root.join("disc.iso");
    let web = root.join("site");
    checked(
        common::alchemii()
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&web)
            .arg("--storage")
            .arg(root.join("library"))
            .args(["--target", "web"]),
    );
    let check = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/web/input-check.mjs");
    checked(
        Command::new("node")
            .arg(check)
            .arg(&web)
            .arg(&disc)
            .arg(root.join("browser")),
    );
}

#[test]
#[ignore = "requires offline wasm32 tooling; set ALCHEMII_CHROME for browser acceptance"]
fn web_site_keeps_both_titles_and_has_no_local_cache() {
    let scratch = Scratch::new();
    let root = std::env::var_os("ALCHEMII_WEB_FIXTURE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| scratch.path().join("site-fixture"));
    generate(&root, MODES[0]);
    let original = root.join("disc.iso");
    let site = root.join("multi");
    let mut disc = fs::read(original).unwrap();

    for (title, code) in [("PWSA00", b"PWSA00"), ("PWSB00", b"PWSB00")] {
        disc[..6].copy_from_slice(code);
        let image = root.join(format!("{title}.iso"));
        fs::write(&image, &disc).unwrap();
        let mut build = common::alchemii();
        build
            .arg("build")
            .arg(image)
            .args(["--target", "web", "--site"])
            .arg(&site)
            .env("ALCHEMII_WEB_SHELL", "off")
            .arg("--storage")
            .arg(root.join("library"));
        if title == "PWSA00" {
            build.arg("--play");
        }
        checked(&mut build);
    }

    let titles: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(site.join("site.json")).unwrap()).unwrap();
    assert_eq!(titles.len(), 2);
    assert_eq!(titles[0]["code"], "PWSA00");
    assert_eq!(titles[1]["code"], "PWSB00");
    for title in titles {
        let path = site.join("titles").join(title["key"].as_str().unwrap());
        assert!(path.join("index.html").is_file());
        assert!(path.join("handover.mjs").is_file());
        assert!(path.join("alchemii-game.wasm").is_file());
        let manifest = path.join("build.json");
        let mut build: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        assert_eq!(build["site"], true);
        assert_eq!(build["id"], title["code"]);
        let paired = title["code"] == "PWSA00";
        assert_eq!(path.join("alchemii-game-play.wasm").is_file(), paired);
        assert_eq!(build["playModule"].is_string(), paired);
        assert_ne!(build["module"], build["playModule"]);
        if !paired {
            build["progressiveDefault"] = serde_json::Value::Bool(true);
            fs::write(manifest, build.to_string()).unwrap();
        }
    }
    assert_eq!(fs::read_dir(site.join("titles")).unwrap().count(), 2);
    assert!(root.join(".alchemii-web-cache").is_dir());

    if std::env::var_os("ALCHEMII_CHROME").is_some() {
        use std::io::{BufRead as _, BufReader};
        use std::process::Stdio;

        // The source was registered by build. Move it so only the first title resolves.
        let picker = root.join("picker.iso");
        fs::rename(root.join("PWSB00.iso"), &picker).unwrap();
        let log = root.join("serve.log");
        let mut server = common::alchemii()
            .arg("serve")
            .arg(&site)
            .args(["--port", "0", "--storage"])
            .arg(root.join("library"))
            .stdout(Stdio::piped())
            .stderr(fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let mut url = String::new();
        BufReader::new(server.stdout.take().unwrap())
            .read_line(&mut url)
            .unwrap();
        let result = Command::new("node")
            .arg(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/web/served-disc-check.mjs"),
            )
            .args(["acceptance", url.trim()])
            .arg(&site)
            .arg(&picker)
            .arg(&log)
            .output();
        let _ = server.kill();
        let _ = server.wait();
        let output = result.unwrap();
        assert!(
            output.status.success(),
            "stdout: {}\nstderr: {}\nserver: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            fs::read_to_string(log).unwrap()
        );
        print!("{}", String::from_utf8_lossy(&output.stdout));
    }
}
