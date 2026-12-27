#![cfg_attr(test, allow(clippy::unwrap_used))]

#[allow(dead_code)]
mod common;

use common::{Scratch, d, fixture, fixture_with_data_address, load_word, mtspr, x};
use std::{fs, process::Command};

#[test]
fn fast_float_register_values_and_controls() {
    let temp = Scratch::new();
    let mut forms = Vec::new();
    for prefix in [4, 59, 63] {
        for xo in [18, 20, 21, 25, 28, 29, 30, 31] {
            let b = if xo == 25 { 0 } else { 3 };
            let c = if xo >= 25 { 4 } else { 0 };
            forms.push(prefix << 26 | 2 << 21 | 2 << 16 | b << 11 | c << 6 | xo << 1);
        }
    }
    for xo in 10..=15 {
        let b = if matches!(xo, 12 | 13) { 0 } else { 3 };
        forms.push(4 << 26 | 2 << 21 | 2 << 16 | b << 11 | 4 << 6 | xo << 1);
    }
    forms.push(63 << 26 | 2 << 21 | 3 << 11 | 12 << 1); // frsp
    let forms: Vec<u32> = forms.into_iter().flat_map(|op| [op, op | 1]).collect();
    // Each call discovers one independently executable case. A case ends in a
    // self-branch so the machine has room to execute its translated fast path.
    let mut code = Vec::new();
    let table = forms.len() + 2;
    for i in 0..forms.len() {
        code.push(0x4800_0001 | ((table + 3 * i - i) * 4) as u32);
    }
    code.push(0x4800_0001 | ((table + 2 * forms.len()) * 4) as u32);
    code.push(0x4800_0000);
    for word in forms {
        code.extend([word, 63 << 26 | 8 << 21 | 583 << 1, 0x4800_0000]);
    }
    code.extend([
        d(57, 1, 4, 4),                                           // psq_lu f1, 4(r4)
        d(56, 2, 4, 8),                                           // psq_l f2, 8(r4)
        4 << 26 | 3 << 21 | 1 << 16 | 2 << 6 | 25 << 1,           // ps_mul f3, f1, f2
        4 << 26 | 5 << 21 | 3 << 16 | 2 << 11 | 1 << 6 | 29 << 1, // ps_madd f5, f3, f1, f2
        d(60, 1, 5, 0),                                           // psq_st f1, 0(r5)
        d(56, 6, 5, 0),                                           // psq_l f6, 0(r5)
        d(60, 5, 5, 8),                                           // psq_st f5, 8(r5)
        0x4800_0000,
    ]);
    let root = temp.path();
    let disc = root.join("float.iso");
    fs::write(&disc, fixture(root, &code, &[]).iso).unwrap();
    let out = root.join("out");
    let built = Command::new(env!("CARGO_BIN_EXE_alchemii"))
        .arg("build")
        .arg(&disc)
        .arg("--out")
        .arg(&out)
        .args(["--fast-float", "--target", "alchemii-unknown-unknown"])
        .arg("--storage")
        .arg(root.join("library"))
        .output()
        .unwrap();
    let generated = out.join("fast-float/generated");
    assert!(
        generated.join("Cargo.toml").is_file(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let mut paired_loads = 0;
    for shard in fs::read_dir(generated.join("llvm")).unwrap() {
        let path = shard.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "ll") {
            continue;
        }
        let ir = fs::read_to_string(path).unwrap();
        for load in ir.lines().filter(|line| line.contains("load <2 x i32>")) {
            paired_loads += 1;
            assert!(load.contains(", align 1,"), "{load}");
        }
    }
    assert!(paired_loads > 0, "the fixture must emit paired float loads");
    let bin = generated.join("src/bin");
    fs::create_dir(&bin).unwrap();
    fs::write(
        bin.join("probe.rs"),
        include_str!("common/fast_float.rs.txt"),
    )
    .unwrap();
    let result = Command::new("cargo")
        .args(["run", "--offline", "--release", "--quiet", "--bin", "probe"])
        .arg("--")
        .arg(table.to_string())
        .current_dir(generated)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn fast_float_ni_matches_default_for_denormals_and_signed_zeros() {
    let tiny_double = f64::from_bits(1);
    let tiny_single = f64::from(f32::from_bits(1));
    let min_single = f64::from(f32::MIN_POSITIVE);
    let quarter_step = tiny_single / 4.0;
    let cases = [
        (63, 21, [tiny_double, tiny_double, 0.0], f64::from_bits(2)),
        (
            63,
            29,
            [f64::MIN_POSITIVE, 0.0, 0.5],
            f64::MIN_POSITIVE / 2.0,
        ),
        (59, 25, [min_single, 0.0, 2.0f64.powi(-23)], tiny_single),
        (59, 21, [min_single - quarter_step, 0.0, 0.0], min_single),
        (59, 21, [tiny_single, quarter_step, 0.0], tiny_single),
        (59, 21, [-quarter_step, -0.0, 0.0], -0.0),
        (4, 21, [-tiny_single, -tiny_single, 0.0], -2.0 * tiny_single),
        (4, 29, [-0.0, -0.0, 1.0], -0.0),
        // The exact product is halfway between singles. The tiny addend
        // decides the direction even though it disappears from the wide sum.
        (
            4,
            29,
            [
                1.0 + 2.0f64.powi(-12),
                2.0f64.powi(-80),
                1.0 + 2.0f64.powi(-12),
            ],
            f64::from(f32::from_bits(0x3f80_1001)),
        ),
        (59, 29, [1.5, 0.25, 2.0], 3.25),
        // The binary64 intermediate hits a midpoint. Direct single rounding
        // sees the additional positive bit and returns the smallest denormal.
        (
            59,
            21,
            [tiny_single / 2.0, 2.0f64.powi(-205), 0.0],
            tiny_single,
        ),
    ];
    let data_address = 0x8000_4000;
    let mut code = Vec::new();
    load_word(&mut code, 4, data_address);
    code.extend([
        d(14, 3, 0, 0),                                     // li r3, 0
        d(15, 0, 0, (alchemii_ppc::HID2_PSE >> 16) as i32), // lis r0, HID2[PSE]@h
        mtspr(0, 920),                                      // mtspr HID2, r0
        (63 << 26) | (29 << 21) | (38 << 1),                // mtfsb1 NI
    ]);
    let mut data = Vec::new();
    for (opcode, xo, inputs, expected) in cases {
        let offset = data.len() as i32;
        data.extend(
            inputs
                .into_iter()
                .chain([expected])
                .flat_map(f64::to_be_bytes),
        );
        for (register, displacement) in [(1, 0), (2, 8), (3, 16)] {
            code.push(d(50, register, 4, offset + displacement)); // lfd
            if opcode == 4 {
                // ps_merge00 copies the loaded double to the other lane.
                code.push(4 << 26 | register << 21 | register << 16 | register << 11 | 528 << 1);
            }
        }
        let b = if xo == 25 { 0 } else { 2 };
        let c = if xo == 21 { 0 } else { 3 };
        code.push(opcode << 26 | 7 << 21 | 1 << 16 | b << 11 | c << 6 | xo << 1);

        let lanes = if opcode == 4 { 2 } else { 1 };
        for lane in 0..lanes {
            if lane == 1 {
                code.push(4 << 26 | 7 << 21 | 7 << 16 | 7 << 11 | 624 << 1); // ps_merge11
            }
            code.push(d(54, 7, 4, 0x400)); // stfd f7, scratch(r4)
            for word in [0, 4] {
                code.extend([
                    d(32, 5, 4, 0x400 + word),       // lwz actual
                    d(32, 6, 4, offset + 24 + word), // lwz expected
                    x(5, 5, 6, 316, false),          // xor r5, r5, r6
                    x(3, 3, 5, 444, false),          // or r3, r3, r5
                ]);
            }
        }
    }
    // Forward, overlapping update-form copies must see the preceding store each iteration.
    load_word(&mut code, 8, 0x1234_5678);
    code.extend([
        d(36, 8, 4, 0x600),
        d(14, 10, 4, 0x5fc),
        d(14, 11, 4, 0x600),
        d(14, 12, 0, 9),
        mtspr(12, 9),
        d(33, 9, 10, 4),
        d(37, 9, 11, 4),
        0x4200_fff8,
        d(32, 5, 4, 0x624),
        x(5, 5, 8, 316, false),
        x(3, 3, 5, 444, false),
    ]);
    // A small same-section integer leaf returns its value to the next guest block.
    let call = code.len();
    code.extend([
        0,
        x(5, 5, 8, 316, false),
        x(3, 3, 5, 444, false),
        0x2803_0000, // cmplwi r3, 0
        0x4082_0008, // bne to the failure loop
        0x4800_0000, // success loop
        0x4800_0000, // failure loop
    ]);
    let success_pc = common::ENTRY + (code.len() as u32 - 2) * 4;
    code[call] = 0x4800_0001 | ((code.len() - call) * 4) as u32;
    code.extend([d(14, 5, 8, 0), 0x4e80_0020]);

    let temp = Scratch::new();
    let root = temp.path();
    let disc = root.join("float-ni.iso");
    fs::write(
        &disc,
        fixture_with_data_address(root, &code, &data, data_address).iso,
    )
    .unwrap();
    let out = root.join("out");
    for fast in [false, true] {
        let mut build = Command::new(env!("CARGO_BIN_EXE_alchemii"));
        build
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(root.join("library"));
        if fast {
            build.arg("--fast-float");
        }
        let built = build.output().unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let dir = if fast {
            out.join("fast-float")
        } else {
            out.clone()
        };
        let report = dir.join("report.json");
        let run = Command::new(dir.join("alchemii-game"))
            .arg(&disc)
            .args(["--max-cycles", "2000", "--report"])
            .arg(&report)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        assert_eq!(report["pc"], success_pc, "fast={fast}");
        if fast {
            let native = cases.len() as u64 - 2;
            assert_eq!(report["float_counts"]["fast"], native);
            assert_eq!(report["float_counts"]["fast_ni"], native);
            assert_eq!(report["float_counts"]["inline_fallback"], 2);
            assert!(report["float_counts"].get("non_ieee").is_none());
        } else {
            assert!(report.get("float_counts").is_none());
        }
    }

    if Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
        && Command::new("rustup")
            .args(["target", "list", "--installed"])
            .output()
            .is_ok_and(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .any(|target| target == "wasm32-unknown-unknown")
            })
    {
        let web = root.join("web");
        let built = Command::new(env!("CARGO_BIN_EXE_alchemii"))
            .arg("build")
            .arg(&disc)
            .args(["--target", "web", "--fast-float", "--out"])
            .arg(&web)
            .args(["--storage"])
            .arg(root.join("library"))
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let dir = web.join("fast-float");
        let output = Command::new("node")
            .arg(dir.join("node-check.mjs"))
            .arg(&disc)
            .arg(dir.join("run"))
            .args(["--cycles", "2000"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("run-report.json")).unwrap()).unwrap();
        assert_eq!(report["pc"], success_pc);
    }
}
