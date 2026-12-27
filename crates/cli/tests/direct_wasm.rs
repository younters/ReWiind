#![cfg_attr(test, allow(clippy::unwrap_used))]

//! Integration tests for direct WebAssembly emission (spec 05g).

#[allow(dead_code)]
mod common;

use common::{ENTRY, Scratch, branch, d, fixture, load_word, mtspr, x};
use alchemii_disc::Disc;
use alchemii_runtime::{Config, HardwareConfig, Host, Profile, desktop};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn checked(output: Output) -> Output {
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn collect_files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(base).unwrap().to_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// Build a synthetic GameCube program exercising integer ALU (including carry, overflow, div
/// edge cases, 6-bit shifts, sign extensions, clz), compares, rotates, CR ops, loops, calls,
/// scalar/reverse/signed/update/multiple/float/psq memory transfers, floating-point ops,
/// special registers, and cache ops, halting at a spin loop whose final PC encodes pass/fail.
fn direct_wasm_program(expected_checksum: Option<u32>) -> (Vec<u32>, u32) {
    let mut code = Vec::new();
    // Enable FP + paired-single in MSR (preserving IR|DR translation!) and HID2;
    // set up scratch base r28 = 0x8001_0000.
    load_word(
        &mut code,
        3,
        alchemii_ppc::MSR_FP | alchemii_ppc::MSR_ME | alchemii_ppc::MSR_IR | alchemii_ppc::MSR_DR,
    );
    code.push(x(3, 0, 0, 146, false)); // mtmsr r3
    load_word(&mut code, 3, alchemii_ppc::HID2_PSE);
    code.push(mtspr(3, 920)); // HID2
    load_word(&mut code, 28, 0x8001_0000);

    // Seed operand registers.
    load_word(&mut code, 4, 0x7fff_fff5);
    load_word(&mut code, 5, 0x8000_0000);
    load_word(&mut code, 6, 0x0000_0023); // shift >= 32 and small divisor
    load_word(&mut code, 7, 0xffff_ffff); // -1
    load_word(&mut code, 8, 0x0000_0000); // 0
    load_word(&mut code, 9, 0x1234_5678);

    // Accumulator in r30.
    code.push(d(14, 30, 0, 0));

    // Arithmetic & flags: add, addc., adde., addo., subfc., subfe., mullw, mulhw, mulhwu,
    // divw (normal, div-by-zero, INT_MIN/-1), divwu (normal, div-by-zero), bitwise, shifts,
    // extsb, extsh, cntlzw.
    for word in [
        x(10, 4, 6, 266, true),         // add.
        x(10, 4, 5, 10, true),          // addc.
        x(11, 10, 9, 138, true),        // adde.
        x(12, 4, 4, 266 | 0x200, true), // addo.
        x(13, 6, 9, 8, true),           // subfc.
        x(14, 13, 4, 136, true),        // subfe.
        x(15, 9, 6, 235, true),         // mullw.
        x(16, 4, 5, 75, true),          // mulhw.
        x(17, 4, 5, 11, true),          // mulhwu.
        x(18, 9, 6, 491, true),         // divw.
        x(19, 5, 7, 491 | 0x200, true), // divwo. INT_MIN / -1
        x(20, 9, 8, 491, true),         // divw. / 0
        x(21, 9, 6, 459, true),         // divwu.
        x(22, 9, 8, 459, true),         // divwu. / 0
        x(23, 9, 4, 60, true),          // andc.
        x(24, 9, 4, 412, true),         // orc.
        x(25, 9, 4, 284, true),         // eqv.
        x(26, 9, 4, 476, true),         // nand.
        x(27, 9, 4, 124, true),         // nor.
        x(10, 9, 6, 24, true),          // slw. (shift 35 -> 0)
        x(11, 9, 6, 536, true),         // srw. (shift 35 -> 0)
        x(12, 5, 6, 792, true),         // sraw. (shift 35 -> -1, CA=1)
        x(13, 9, 0, 954, true),         // extsb.
        x(14, 9, 0, 922, true),         // extsh.
        x(15, 9, 0, 26, true),          // cntlzw.
        // Rotates + CR ops + compares + mfcr/mtcrf/mcrxr.
        d(21, 9, 16, (7 << 11) | (4 << 6) | (27 << 1) | 1), // rlwinm.
        d(20, 4, 16, (3 << 11) | (8 << 6) | (19 << 1) | 1), // rlwimi.
        x(4, 9, 5, 0, false),                               // cmpw cr1
        x(0, 9, 5, 32, false),                              // cmplw cr0
        19 << 26 | 7 << 21 | 1 << 16 | 2 << 11 | 257 << 1,  // crand
        19 << 26 | 4 << 21,                                 // mcrf cr1, cr0
        x(17, 0, 0, 19, false),                             // mfcr r17
        x(0, 0, 0, 512, false),                             // mcrxr cr0
    ] {
        code.push(word);
        // Fold destination / CR into r30 so every operation affects final checksum.
        code.push(x(30, 30, 17, 316, false)); // xor r30, r30, r17
        code.push(x(30, 30, 10, 266, false)); // add r30, r30, r10
        code.push(x(30, 30, 11, 316, false)); // xor r30, r30, r11
        code.push(x(30, 30, 12, 266, false)); // add r30, r30, r12
        code.push(x(30, 30, 13, 316, false)); // xor r30, r30, r13
        code.push(x(30, 30, 14, 266, false)); // add r30, r30, r14
        code.push(x(30, 30, 15, 316, false)); // xor r30, r30, r15
        code.push(x(30, 30, 16, 266, false)); // add r30, r30, r16
        code.push(x(30, 30, 18, 316, false)); // xor r30, r30, r18
        code.push(x(30, 30, 19, 266, false)); // add r30, r30, r19
        code.push(x(30, 30, 20, 316, false)); // xor r30, r30, r20
        code.push(x(30, 30, 21, 266, false)); // add r30, r30, r21
        code.push(x(30, 30, 22, 316, false)); // xor r30, r30, r22
    }

    // Memory ops: scalar store/load (byte/half/word/signed-half/byte-reversed/update),
    // dcbz, stmw/lmw, stfs/lfs/stfd/lfd, float arithmetic, psq_st/psq_l.
    code.extend([
        x(0, 0, 28, 1014, false),  // dcbz r0, r28
        d(36, 9, 28, 0),           // stw r9, 0(r28)
        d(38, 9, 28, 4),           // stb r9, 4(r28)
        d(44, 9, 28, 6),           // sth r9, 6(r28)
        d(34, 10, 28, 4),          // lbz r10, 4(r28)
        d(40, 11, 28, 6),          // lhz r11, 6(r28)
        d(42, 12, 28, 6),          // lha r12, 6(r28)
        d(32, 13, 28, 0),          // lwz r13, 0(r28)
        d(14, 25, 0, 8),           // li r25, 8
        x(9, 28, 25, 662, false),  // stwbrx r9, r28, r25
        x(14, 28, 25, 534, false), // lwbrx r14, r28, r25
        d(47, 29, 28, 0x20),       // stmw r29, 0x20(r28)
        d(46, 29, 28, 0x20),       // lmw r29, 0x20(r28)
        // Float load/arith/store round-trip
        d(48, 1, 28, 0),                                  // lfs f1, 0(r28)
        d(48, 2, 28, 8),                                  // lfs f2, 8(r28)
        63 << 26 | 3 << 21 | 1 << 16 | 2 << 11 | 21 << 1, // fadd f3, f1, f2
        63 << 26 | 4 << 21 | 3 << 16 | 2 << 11 | 20 << 1, // fsub f4, f3, f2
        d(52, 4, 28, 0x40),                               // stfs f4, 0x40(r28)
        d(54, 3, 28, 0x48),                               // stfd f3, 0x48(r28)
        d(50, 5, 28, 0x48),                               // lfd f5, 0x48(r28)
        d(60, 5, 28, 0x50),                               // psq_st f5, 0x50(r28), 0, 0
        d(56, 6, 28, 0x50),                               // psq_l f6, 0x50(r28), 0, 0
        d(32, 15, 28, 0x40),                              // lwz r15, 0x40(r28)
        d(32, 16, 28, 0x48),                              // lwz r16, 0x48(r28)
        x(30, 30, 10, 316, false),
        x(30, 30, 11, 266, false),
        x(30, 30, 12, 316, false),
        x(30, 30, 13, 266, false),
        x(30, 30, 14, 316, false),
        x(30, 30, 15, 266, false),
        x(30, 30, 16, 316, false),
    ]);

    // A signalling NaN must keep its quiet bit clear when widened by lfs.
    // Also exercise a fused result just below an f32 rounding midpoint:
    // 1.5 * (1 + 2^-23) - 2^-64. Rounding the sum to f64 first would lose
    // the addend, then round the midpoint up instead of down.
    for (offset, bits) in [
        (0x90, 0x7f80_0001),
        (0x94, 1.5f32.to_bits()),
        (0x98, 0x3f80_0001),
        (0x9c, 0x9f80_0000),
    ] {
        load_word(&mut code, 9, bits);
        code.push(d(36, 9, 28, offset));
    }
    code.extend([
        d(48, 7, 28, 0x90),
        d(54, 7, 28, 0xa0),
        d(48, 8, 28, 0x94),
        d(48, 9, 28, 0x98),
        d(48, 10, 28, 0x9c),
        59 << 26 | 11 << 21 | 8 << 16 | 10 << 11 | 9 << 6 | 29 << 1, // fmadds
        d(52, 11, 28, 0xa8),
        d(32, 9, 28, 0xa0),
        x(30, 30, 9, 316, false),
        d(32, 9, 28, 0xa8),
        x(30, 30, 9, 266, false),
        d(14, 9, 0, 3),
        mtspr(9, 9),
        0x4200_0005, // bdnzl +4 must decrement CTR despite identical successors
        x(9, 9, 0, 339, false),
        x(30, 30, 9, 266, false),
    ]);

    // Counted backward loop (bdnz) + forward subroutine call (bl / blr).
    let bl_index = code.len() + 4;
    let mfspr =
        |rt: u32, spr: u32| 31 << 26 | rt << 21 | (spr & 31) << 16 | (spr >> 5) << 11 | 339 << 1;
    code.extend([
        d(14, 27, 0, 12),    // li r27, 12
        mtspr(27, 9),        // mtctr r27
        d(14, 30, 30, 7),    // addi r30, r30, 7
        0x4200_fffc,         // bdnz -4
        0x4800_0001,         // placeholder for `bl callee`
        d(36, 30, 28, 0x80), // stw r30, 0x80(r28)
        mtspr(30, 272),      // mtspr SPRG0, r30
        mfspr(3, 272),       // mfspr r3, SPRG0
    ]);
    if let Some(expected) = expected_checksum {
        load_word(&mut code, 4, expected);
        code.push(x(0, 3, 4, 32, false)); // cmplw cr0, r3, r4
        code.push(0x4182_0008); // beq +8 (spin_pass)
        code.push(0x4800_0000); // spin_fail: b .
    }
    let pass_pc = ENTRY + (code.len() as u32) * 4;
    code.push(0x4800_0000); // spin_pass: b .

    let callee_index = code.len();
    let delta = ((callee_index - bl_index) as i32) * 4;
    code[bl_index] = 0x4800_0001 | ((delta as u32) & 0x03ff_fffc);
    // Callee: r30 = r30 * 3 + 11; blr
    code.extend([
        d(7, 30, 30, 3),   // mulli r30, r30, 3
        d(14, 30, 30, 11), // addi r30, r30, 11
        0x4e80_0020,       // blr
    ]);

    (code, pass_pc)
}

#[test]
fn builds_and_runs_exact_fixture_without_clang_matching_fallback() {
    struct NullHost;
    impl Host for NullHost {}

    let root = Scratch::new();
    let disc = root.path().join("extracted");

    // Step 1: Compute the exact expected checksum using the in-process reference evaluator.
    let (probe_code, probe_pc) = direct_wasm_program(None);
    fixture(root.path(), &probe_code, &[]);
    let mut probe_disc = Disc::open(&disc).unwrap();
    let mut machine = desktop::boot(
        &mut probe_disc,
        Config::new(Profile::GameCube),
        HardwareConfig::default(),
        Vec::new(),
        NullHost,
    )
    .unwrap();
    machine.run(20_000);
    assert_eq!(
        machine.cpu.pc, probe_pc,
        "reference evaluator did not reach spin loop"
    );
    let expected_checksum = machine.cpu.gpr[3];
    assert_ne!(expected_checksum, 0, "checksum should be non-trivial");

    // Step 2: Rebuild fixture embedding the expected checksum (branches to `pass_pc` iff exact).
    let (code, pass_pc) = direct_wasm_program(Some(expected_checksum));
    fixture(root.path(), &code, &[]);

    let web_direct_a = root.path().join("a/site");
    let web_direct_b = root.path().join("b/site");
    let web_fallback = root.path().join("web-fallback");
    let shared_target = shared_target();

    // Build twice with ALCHEMII_CLANG pointing to a nonexistent binary to prove zero clang dependency.
    for out in [&web_direct_a, &web_direct_b] {
        checked(
            Command::new(env!("CARGO_BIN_EXE_alchemii"))
                .arg("build")
                .arg(&disc)
                .args(["--target", "web", "--out"])
                .arg(out)
                .arg("--storage")
                .arg(root.path().join("library"))
                .env("CARGO_TARGET_DIR", &shared_target)
                .env("ALCHEMII_CLANG", "/nonexistent/alchemii-clang")
                .output()
                .unwrap(),
        );
    }

    let objects = |site: &Path| {
        let files = collect_files(&site.parent().unwrap().join(".alchemii-web-cache"));
        assert!(
            !files
                .keys()
                .any(|p| p.extension().is_some_and(|e| e == "ll"))
        );
        files
            .into_iter()
            .filter(|(p, _)| p.extension().is_some_and(|e| e == "o"))
            .collect::<BTreeMap<_, _>>()
    };
    let a = objects(&web_direct_a);
    assert!(!a.is_empty());
    assert!(a == objects(&web_direct_b), "Stage 4 objects differ");

    // Both fresh direct-Wasm builds must emit byte-identical `alchemii-game.wasm`.
    let wasm_a = fs::read(web_direct_a.join("alchemii-game.wasm")).unwrap();
    let wasm_b = fs::read(web_direct_b.join("alchemii-game.wasm")).unwrap();
    assert!(
        wasm_a == wasm_b,
        "direct-Wasm output must be byte-identical across fresh builds"
    );

    // Build reference `--no-translate` web module for differential execution in Node.
    checked(
        Command::new(env!("CARGO_BIN_EXE_alchemii"))
            .arg("build")
            .arg(&disc)
            .args(["--target", "web", "--no-translate", "--out"])
            .arg(&web_fallback)
            .arg("--storage")
            .arg(root.path().join("library"))
            .env("CARGO_TARGET_DIR", &shared_target)
            .output()
            .unwrap(),
    );

    // Execute both Wasm modules in Node and compare exact guest state & reports.
    let run_node = |dir: &Path, prefix: &Path| -> (serde_json::Value, serde_json::Value) {
        let out = checked(
            Command::new("node")
                .arg(dir.join("node-check.mjs"))
                .arg(&disc)
                .arg(prefix)
                .args(["--cycles", "20000"])
                .output()
                .unwrap(),
        );
        let summary: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("node-check JSON stdout");
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(format!("{}-report.json", prefix.display())).unwrap())
                .expect("report JSON");
        (summary, report)
    };

    let (direct_summary, direct_report) = run_node(&web_direct_a, &root.path().join("run-direct"));
    let (fallback_summary, fallback_report) =
        run_node(&web_fallback, &root.path().join("run-fallback"));

    // Confirm translated code actually executed (not just fallback).
    let translated = direct_report["translated"]
        .as_u64()
        .expect("report has translated count");
    assert!(
        translated > 0,
        "expected direct-Wasm translated instructions > 0, got {direct_report}"
    );
    assert_eq!(
        fallback_report["translated"].as_u64(),
        Some(0),
        "reference build should run purely in fallback"
    );

    // Translation counters differ by design. Compare guest state independently.
    assert_eq!(direct_summary["cycles"], fallback_summary["cycles"]);
    for key in ["pc", "lr", "sp", "msr", "cycles", "exception_counts"] {
        assert_eq!(
            direct_report.get(key).expect(key),
            &fallback_report[key],
            "{key}"
        );
    }
    assert_eq!(
        direct_report["pc"].as_u64(),
        Some(u64::from(pass_pc)),
        "direct-Wasm checksum did not match reference evaluator: {direct_report}"
    );
}

#[test]
fn missing_wasm_features_name_the_requirement_before_startup() {
    checked(
        Command::new("node")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/web/wasm-features.mjs"))
            .output()
            .unwrap(),
    );
}

fn shared_target() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_alchemii"))
        .parent()
        .expect("binary directory")
        .join("direct-wasm-games")
}

/// Extend the Exact probe with two paths to the same callee, a forward
/// switch, a counted copy, a time-base read, and 128 distinct stack frames.
/// Publish the checksum in r1 so node-check exposes it independently of PC.
fn play_program() -> (Vec<u32>, Vec<u8>, u32) {
    let (mut code, spin) = direct_wasm_program(None);
    let park = ((spin - ENTRY) / 4) as usize;
    code[park] = branch(park, code.len(), true);
    load_word(&mut code, 12, spin + 4);
    code.extend([mtspr(12, 9), 0x4e80_0421]); // mtctr; bctrl
    // Make both switch arms discoverable through the DOL data table.
    load_word(&mut code, 11, common::DATA);
    code.extend([
        d(14, 10, 0, 4),
        x(12, 11, 10, 23, false),
        mtspr(12, 9),
        0x4e80_0420,
    ]);
    let first = ENTRY + 4 * code.len() as u32;
    let data = [first, first + 4]
        .into_iter()
        .flat_map(u32::to_be_bytes)
        .collect();
    code.extend([0x4800_0000, d(14, 30, 30, 13)]);
    code.extend([
        x(7, 0, 0, 83, false),   // mfmsr
        x(7, 0, 0, 146, false),  // mtmsr, unchanged
        x(8, 12, 8, 371, false), // mftb
        x(30, 30, 8, 316, false),
        0x4c00_012c, // isync
    ]);
    // Resume in the middle of a function via rfi to the caller's LR.
    let rfi_call = code.len();
    code.push(0);
    // Call a function whose body lies before its entry, first with a link and then through
    // a `bctr` out of another function. Both return here.
    let later_calls = code.len();
    code.extend([0, 0]);
    // Exact single inputs with distinct paired lanes.
    for (i, value) in [1.5f32, 2.0, 3.0, 4.0].into_iter().enumerate() {
        load_word(&mut code, 9, value.to_bits());
        code.push(d(36, 9, 28, 0x100 + 4 * i as i32));
    }
    code.extend([
        d(56, 1, 28, 0x100),
        d(56, 2, 28, 0x108),
        4 << 26 | 3 << 21 | 1 << 16 | 2 << 11 | 21 << 1, // ps_add
        4 << 26 | 4 << 21 | 3 << 16 | 2 << 6 | 25 << 1,  // ps_mul
        4 << 26 | 5 << 21 | 4 << 16 | 2 << 11 | 18 << 1, // ps_div
        d(60, 5, 28, 0x110),
        59 << 26 | 6 << 21 | 1 << 16 | 2 << 11 | 21 << 1, // fadds
        63 << 26 | 7 << 21 | 6 << 16 | 1 << 11 | 2 << 6 | 29 << 1, // fmadd, fused fallback
        d(52, 7, 28, 0x118),
        // Float span (lfs + lfs + stfs + lfd + stfd) and pointer-chase (`lwz r15, 0(r15); lwz r16, 4(r15)`).
        d(48, 8, 28, 0x100),  // lfs f8, 0x100(r28)
        d(48, 9, 28, 0x104),  // lfs f9, 0x104(r28)
        d(52, 8, 28, 0x120),  // stfs f8, 0x120(r28)
        d(52, 9, 28, 0x124),  // stfs f9, 0x124(r28)
        d(50, 10, 28, 0x120), // lfd f10, 0x120(r28)
        d(54, 10, 28, 0x128), // stfd f10, 0x128(r28)
        d(14, 15, 28, 0x140), // addi r15, r28, 0x140 (node B)
        d(36, 15, 28, 0x130), // stw r15, 0x130(r28) (node A.next = &node B)
        d(14, 16, 0, 0x1234),
        d(36, 16, 28, 0x144), // stw r16, 0x144(r28) (node B.val = 0x1234)
        d(14, 15, 28, 0x130), // addi r15, r28, 0x130 (node A)
        d(32, 15, 15, 0),     // lwz r15, 0(r15) -> must NOT group with next lwz!
        d(32, 16, 15, 4),     // lwz r16, 4(r15) -> reads node B.val = 0x1234
        x(30, 30, 16, 316, false),
        d(14, 4, 28, 0x10f),
        d(14, 3, 28, 0x2ff),
        d(14, 6, 0, 128),
        mtspr(6, 9),
        d(35, 0, 4, 1),
        d(39, 0, 3, 1),
        0x4200_fff8, // lbzu; stbu; bdnz
    ]);
    for off in [0x300, 0x304, 0x308] {
        code.extend([d(32, 10, 28, off), x(30, 30, 10, 266, false)]);
    }
    load_word(&mut code, 9, 0xcc00_8000);
    code.extend([
        d(14, 10, 0, 0),
        d(36, 10, 9, 0),
        d(44, 10, 9, 0),
        d(38, 10, 9, 0),
    ]);
    // Small backwards regions keep CR and XER in locals across blocks.
    // Seed both in the caller and observe both after returning, so a
    // missing write mask cannot hide behind a later write in the region.
    code.extend([
        d(14, 4, 0, 2),
        mtspr(4, 9),
        d(15, 6, 0, 0xe000),
        mtspr(6, 1),
        x(6, 0, 0, 144, false) | (0xff << 12), // mtcrf 255,r6
    ]);
    let carry_loop = code.len();
    code.extend([0, d(14, 4, 0, 2), mtspr(4, 9), mtspr(6, 1)]);
    let clear_loop = code.len();
    code.extend([
        0,
        x(7, 0, 0, 19, false),  // mfcr r7
        x(8, 1, 0, 339, false), // mfxer r8
        x(30, 30, 7, 316, false),
        x(30, 30, 8, 266, false),
    ]);
    load_word(&mut code, 5, 0x8008_0000);
    let call = code.len();
    code.extend([branch(call, call + 3, true), d(14, 1, 30, 0), 0x4800_0000]);
    for _ in 0..128 {
        let start = code.len();
        code.extend([
            0x7c08_02a6,
            d(37, 0, 5, -4),
            branch(start + 2, start + 8, true),
            d(32, 0, 5, 0),
            d(14, 5, 5, 4),
            mtspr(0, 8),
            d(14, 30, 30, 1),
            0x4e80_0020,
        ]);
    }
    code.push(0x4e80_0020);
    code[rfi_call] = branch(rfi_call, code.len(), true);
    code.extend([
        x(4, 8, 0, 339, false),
        mtspr(4, 26),
        x(7, 0, 0, 83, false),
        mtspr(7, 27),
        d(14, 30, 30, 19),
        0x4c00_0064,
    ]);
    let body = code.len();
    code.extend([
        x(30, 30, 4, 316, false), // xor r30,r30,r4
        d(14, 30, 30, 0x55),
        0x4e80_0020,
    ]);
    let entry = code.len();
    code.extend([d(14, 4, 4, 3), branch(entry + 1, body, false)]);
    let jump = code.len();
    load_word(&mut code, 4, ENTRY + 4 * entry as u32);
    code.extend([mtspr(4, 9), d(14, 30, 30, 0x21), 0x4e80_0420]); // mtctr; addi; bctr
    code[later_calls] = branch(later_calls, entry, true);
    code[later_calls + 1] = branch(later_calls + 1, jump, true);
    code[carry_loop] = branch(carry_loop, code.len(), true);
    code.extend([
        x(0, 0, 0, 512, false), // mcrxr cr0
        0x4800_0008,            // b to addic
        0x4800_0000,
        d(12, 4, 4, -1), // addic r4,r4,-1
        0x4200_fff0,     // bdnz to mcrxr
        0x4e80_0020,
    ]);
    // Only mcrxr writes XER here. The second block must see it cleared.
    code[clear_loop] = branch(clear_loop, code.len(), true);
    code.extend([
        x(4, 0, 0, 512, false), // mcrxr cr1
        0x4800_0008,
        0x4800_0000,
        x(8, 0, 0, 512, false), // mcrxr cr2
        0x4200_fff0,
        0x4e80_0020,
    ]);
    (code, data, ENTRY + 4 * (call as u32 + 2))
}

struct PlayBuild {
    objects: BTreeMap<PathBuf, Vec<u8>>,
    wasm: Vec<u8>,
    shard_size: usize,
}

fn play_build(root: &Path, name: &str, policy: Option<&str>) -> PlayBuild {
    struct NullHost;
    impl Host for NullHost {}
    let (code, data, pc) = play_program();
    fixture(root, &code, &data);
    let disc = root.join("extracted");
    let mut reference = desktop::boot(
        &mut Disc::open(&disc).expect("fixture"),
        Config::new(Profile::GameCube),
        HardwareConfig::default(),
        Vec::new(),
        NullHost,
    )
    .expect("reference boot");
    reference.run(50000);
    assert_eq!(
        reference.cpu.pc, pc,
        "reference failed to reach the final spin"
    );
    let checksum = reference.cpu.gpr[1];
    assert_ne!(checksum, 0);
    let out = root.join(name);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_alchemii"));
    cmd.arg("build")
        .arg(&disc)
        .args(["--target", "web", "--play", "--out"])
        .arg(&out)
        .arg("--storage")
        .arg(root.join("library"))
        .env("ALCHEMII_CLANG", "/nonexistent/alchemii-clang")
        .env("CARGO_TARGET_DIR", shared_target());
    if let Some(policy) = policy {
        cmd.args(["--play-tiers", policy]);
        if policy == "profile" {
            let bytes: Vec<_> = code.iter().flat_map(|word| word.to_be_bytes()).collect();
            let hash = alchemii_runtime::section_sha256(&bytes);
            // A hot caller, cold child and hot grandchild in the acyclic chain.
            let profile: Vec<_> = [0, pc + 4 - ENTRY, pc + 68 - ENTRY]
                .into_iter()
                .map(|offset| {
                    serde_json::json!({
                        "module":0,"section":0,"section_sha256":hash,"offset":offset,"count":1
                    })
                })
                .collect();
            let path = root.join("profile.json");
            fs::write(&path, serde_json::to_vec(&profile).expect("profile JSON"))
                .expect("write profile");
            cmd.arg("--play-profile").arg(path);
        }
    }
    let build = checked(cmd.output().expect("build Play fixture"));
    if matches!(policy, Some("compact" | "profile")) {
        let log = String::from_utf8_lossy(&build.stderr);
        assert!(
            log.contains("shared compact helpers") && !log.contains("not measured"),
            "{log}"
        );
    }
    let cache = collect_files(&out.join(".alchemii-web-cache"));
    assert!(
        !cache
            .keys()
            .any(|p| p.extension().is_some_and(|e| e == "ll"))
    );
    let objects: BTreeMap<_, _> = cache
        .into_iter()
        .filter(|(path, _)| path.extension().is_some_and(|e| e == "o"))
        .map(|(path, data)| (PathBuf::from(path.file_name().expect("object name")), data))
        .collect();
    assert!(objects.contains_key(Path::new("play_targets.o")));
    let shard_size = objects
        .iter()
        .filter(|(path, _)| path.to_string_lossy().starts_with("shard"))
        .map(|(_, data)| data.len())
        .sum();
    assert!(shard_size > 0);
    let site = out.join("play-v2");
    let wasm = fs::read(site.join("alchemii-game.wasm")).expect("linked module");
    eprintln!(
        "{name}: shards {shard_size} bytes, module {} bytes",
        wasm.len()
    );
    let settings = root.join("settings.json");
    fs::write(&settings, r#"{"play":true}"#).expect("enable copy loops");
    checked(
        Command::new("node")
            .arg("--stack-size=384")
            .arg(site.join("node-check.mjs"))
            .arg(&disc)
            .arg(root.join(name.to_owned() + "-run"))
            .args(["--cycles", "50000", "--config"])
            .arg(settings)
            .output()
            .expect("run Node"),
    );
    let report: serde_json::Value = serde_json::from_slice(
        &fs::read(root.join(format!("{name}-run-report.json"))).expect("guest report"),
    )
    .expect("JSON");
    assert!(
        report["translated"].as_u64().is_some_and(|v| v > 0),
        "{report}"
    );
    assert_eq!(report["pc"], pc, "{report}");
    assert_eq!(report["sp"], checksum, "{report}");
    PlayBuild {
        objects,
        wasm,
        shard_size,
    }
}

#[test]
fn play_v2_direct_wasm_runs_without_clang_and_matches_reference() {
    let root = Scratch::new();
    let a = play_build(root.path(), "full-a", None);
    let b = play_build(root.path(), "full-b", None);
    assert!(
        a.objects == b.objects,
        "Stage 4 objects differ across fresh builds"
    );
    assert!(
        a.wasm == b.wasm,
        "linked modules differ across fresh builds"
    );
}

#[test]
fn play_v2_direct_wasm_compact_tier_builds_smaller_and_matches() {
    let root = Scratch::new();
    let full = play_build(root.path(), "full", None);
    let compact = play_build(root.path(), "compact", Some("compact"));
    assert!(
        compact.shard_size < full.shard_size,
        "compact {} >= full {}",
        compact.shard_size,
        full.shard_size
    );
}

#[test]
fn play_v2_direct_wasm_profile_crossings_match() {
    let root = Scratch::new();
    let mixed = play_build(root.path(), "mixed", Some("profile"));
    let targets = &mixed.objects[Path::new("play_targets.o")];
    assert!(String::from_utf8_lossy(targets).contains("warm_direct_regions"));
}
