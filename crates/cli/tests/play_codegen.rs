#![cfg_attr(test, allow(clippy::unwrap_used))]

#[allow(dead_code)]
mod common;

use common::{Scratch, branch, d, fixture_with_data_address, load_word, mtspr, x};
use std::{fs, path::Path, process::Command};

fn ps(op: u32, d: u32, a: u32, b: u32, c: u32, xo: u32) -> u32 {
    (op << 26) | (d << 21) | (a << 16) | (b << 11) | (c << 6) | (xo << 1)
}

// Stop-PC mode disables bulk execution. Let the guest park in a loop and inspect
// the registers it published after running through normal compiled dispatch.
fn normal_report(dir: &Path, disc: &Path) -> serde_json::Value {
    report_of(Command::new(dir.join("alchemii-game")), dir, disc)
}

fn report_of(mut game: Command, dir: &Path, disc: &Path) -> serde_json::Value {
    let report = dir.join("report.json");
    let run = game
        .current_dir(dir)
        .arg(disc)
        .args(["--headless", "--max-cycles", "8192", "--report"])
        .arg(&report)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    serde_json::from_slice(&fs::read(report).unwrap()).unwrap()
}

#[test]
fn play_codegen_matches_exact_across_float_ps_hoisted_memory_and_quantized_int() {
    let data_address = 0x8000_4000;
    let mut data = Vec::new();
    // 8 f32 inputs at offset 0..32 (4 pairs)
    for v in [1.5f32, -2.25, 3.0, 0.5, -4.0, 2.5, 0.25, 1.75] {
        data.extend_from_slice(&v.to_be_bytes());
    }
    // 2 f64 inputs at offset 32..48
    for v in [12.5f64, -3.25f64] {
        data.extend_from_slice(&v.to_be_bytes());
    }
    // 4 u16 integer quantized inputs at offset 48..56 (scale = 2 -> divide by 4)
    for v in [40u16, 84, 12, 100] {
        data.extend_from_slice(&v.to_be_bytes());
    }
    // CodeWarrior int-to-float magic double (2^52 + 2^31) at offset 56..64
    data.extend_from_slice(&0x4330_0000_8000_0000u64.to_be_bytes());
    // Scratch space at offset 64..256
    data.resize(256, 0);

    let mut code = Vec::new();
    load_word(&mut code, 4, data_address);
    // Enable HID2[PSE] so paired-single and single-splat Play path is active.
    code.extend([
        d(15, 0, 0, (alchemii_ppc::HID2_PSE >> 16) as i32), // lis r0, HID2[PSE]@h
        mtspr(0, 920),                                      // mtspr HID2, r0
        // Set GQR0 = 0 (float32), GQR1 = u16 load/store with scale 2 ((2<<8|5)<<16 | (2<<8|5))
        d(14, 0, 0, 0),
        mtspr(0, 912),
    ]);
    load_word(&mut code, 5, (0x0205 << 16) | 0x0205);
    code.push(mtspr(5, 913)); // GQR1 = u16, scale 2
    // Enable MSR[FP] like real games do; Play's float fast path requires it.
    code.extend([
        0x7c00_00a6,         // mfmsr r0
        d(24, 0, 0, 0x2000), // ori r0, r0, MSR[FP]
        0x7c00_0124,         // mtmsr r0
    ]);
    // Supply both full-precision operands across the function boundary.
    code.extend([
        d(15, 16, 0, 0x4330),  // lis r16, 0x4330
        d(15, 17, 0, -0x8000), // lis r17, 0x8000
        d(24, 17, 17, 42),     // ori r17, r17, 42  (int 42 ^ 0x80000000)
        d(36, 16, 4, 104),     // stw r16, 104(r4)
        d(36, 17, 4, 108),     // stw r17, 108(r4)
        d(50, 20, 4, 104),     // lfd f20, 104(r4)  (2^52 + 2^31 + 42)
        d(50, 21, 4, 56),      // lfd f21, 56(r4)   (2^52 + 2^31)
    ]);
    // Play computes its FP fast-path guard (HID2[PSE], MSR[FP], FPSCR) once at function entry,
    // so the float body must live in its own function entered after HID2 is set; otherwise every
    // float op bails to Exact and this test never exercises Play's float codegen.
    let call_body = code.len();
    code.push(0); // patched: bl float_body
    // Publish both results in registers included in the normal execution report.
    code.extend([d(14, 1, 18, 0), mtspr(3, 8), 0x4800_0000]);
    let float_body = code.len();

    // 1. Hoisted paired-single float + arithmetic run (psq_l, ps_madd, ps_msub, ps_sum0, ps_merge01, ps_sel, ps_abs, ps_neg, psq_st)
    code.extend([
        d(56, 1, 4, 0),          // psq_l f1, 0(r4), 0, qr0
        d(56, 2, 4, 8),          // psq_l f2, 8(r4), 0, qr0
        d(56, 3, 4, 16),         // psq_l f3, 16(r4), 0, qr0
        d(56, 4, 4, 24),         // psq_l f4, 24(r4), 0, qr0
        ps(4, 5, 1, 3, 2, 29),   // ps_madd f5, f1, f2, f3
        ps(4, 6, 5, 4, 2, 28),   // ps_msub f6, f5, f2, f4
        ps(4, 7, 6, 1, 0, 21),   // ps_add f7, f6, f1
        ps(4, 7, 7, 2, 0, 20),   // ps_sub f7, f7, f2
        ps(4, 8, 7, 3, 4, 10),   // ps_sum0 f8, f7, f4, f3
        ps(4, 9, 8, 6, 0, 560),  // ps_merge01 f9, f8, f6
        ps(4, 10, 0, 9, 0, 264), // ps_abs f10, f9
        ps(4, 11, 1, 10, 9, 23), // ps_sel f11, f1, f9, f10
        d(60, 11, 4, 64),        // psq_st f11, 64(r4), 0, qr0
        // Scalar single ops + lfs / stfs
        d(48, 12, 4, 0),            // lfs f12, 0(r4)
        d(48, 13, 4, 4),            // lfs f13, 4(r4)
        ps(59, 14, 12, 13, 0, 21),  // fadds f14, f12, f13
        ps(59, 14, 14, 12, 13, 29), // fmadds f14, f14, f13, f12
        d(52, 14, 4, 72),           // stfs f14, 72(r4)
        // Double ops + fcmpu + fctiwz + stfiwx
        d(50, 15, 4, 32),          // lfd f15, 32(r4)
        d(50, 16, 4, 40),          // lfd f16, 40(r4)
        ps(63, 17, 15, 16, 0, 21), // fadd f17, f15, f16  (9.25)
        ps(63, 18, 0, 17, 0, 15),  // fctiwz f18, f17     (9)
        d(14, 6, 0, 80),           // li r6, 80
        x(18, 4, 6, 983, false),   // stfiwx f18, r4, r6  -> 9 at 80(r4)
        ps(63, 0, 15, 16, 0, 0),   // fcmpu cr0, f15, f16 (12.5 > -3.25 -> GT)
        d(14, 7, 0, 1),            // li r7, 1
        0x4181_0008,               // bgt +8
        d(14, 7, 0, 0),            // li r7, 0
        // Integer quantized psq_l / psq_st using GQR1 (cold helper fallback)
        d(56, 19, 4, 48) | (1 << 12), // psq_l f19, 48(r4), 0, qr1 -> (10.0, 21.0)
        d(60, 19, 4, 88),             // psq_st f19, 88(r4), 0, qr0
        // CodeWarrior 0x43300000 int-to-float `lfd` + `fsubs` idiom (must compute in f64 before rounding!)
        ps(59, 22, 20, 21, 0, 20), // fsubs f22, f20, f21 -> 42.0f (NOT 0.0f!)
        d(52, 22, 4, 112),         // stfs f22, 112(r4)
        // Hoisted scalar load/store group (lwz, stw, lwbrx, stwbrx)
        d(32, 8, 4, 64),   // lwz r8, 64(r4)
        d(32, 9, 4, 68),   // lwz r9, 68(r4)
        d(32, 10, 4, 72),  // lwz r10, 72(r4)
        d(32, 11, 4, 80),  // lwz r11, 80(r4)
        d(32, 12, 4, 88),  // lwz r12, 88(r4)
        d(32, 13, 4, 92),  // lwz r13, 92(r4)
        d(32, 18, 4, 112), // lwz r18, 112(r4) (0x42280000 = 42.0f)
        d(36, 8, 4, 128),  // stw r8, 128(r4)
        d(36, 9, 4, 132),  // stw r9, 132(r4)
        d(32, 14, 4, 128), // lwz r14, 128(r4)
        d(32, 15, 4, 132), // lwz r15, 132(r4)
        // Combine everything into r3 checksum
        x(14, 3, 15, 316, false), // xor r3, r14, r15
        x(3, 3, 10, 316, false),  // xor r3, r3, r10
        x(3, 3, 11, 266, false),  // add r3, r3, r11
        x(3, 3, 12, 316, false),  // xor r3, r3, r12
        x(3, 3, 13, 316, false),  // xor r3, r3, r13
        x(3, 3, 18, 316, false),  // xor r3, r3, r18
        x(3, 3, 7, 266, false),   // add r3, r3, r7
        0x4e80_0020,              // blr
    ]);
    code[call_body] = branch(call_body, float_body, true);

    let temp = Scratch::new();
    let root = temp.path();
    let disc = root.join("play.iso");
    fs::write(
        &disc,
        fixture_with_data_address(root, &code, &data, data_address).iso,
    )
    .unwrap();
    let out = root.join("out");

    let mut results = Vec::new();
    // Play code by clang as well, which other systems and `--compiler llvm` get.
    let ours = common::PLAY_BUILDS.map(|(play, tiers)| (play, tiers, false));
    for (play, tiers, clang) in ours.into_iter().chain([(true, None, true)]) {
        let mut build = common::alchemii();
        build
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(root.join("library"));
        if play {
            build.arg("--play");
            if let Some(policy) = tiers {
                build.args(["--play-tiers", policy]);
            }
        }
        if clang {
            build.args(["--compiler", "llvm"]);
        }
        let built = build.output().unwrap();
        assert!(
            built.status.success(),
            "play={play}: {}",
            String::from_utf8_lossy(&built.stderr)
        );
        let dir = if play {
            out.join("play-v2")
        } else {
            out.clone()
        };
        let report = normal_report(&dir, &disc);
        assert_eq!(report["sp"], 42.0_f32.to_bits(), "play={play}: fsubs");
        results.push(report["lr"].as_u64().unwrap());

        // The same shards as a game library, played by the app (spec 01b).
        if play && cfg!(unix) {
            let split = root.join("split");
            let built = build
                .args(["--desktop", "--split", "--out"])
                .arg(&split)
                .output()
                .unwrap();
            assert!(
                built.status.success(),
                "split {tiers:?}: {}",
                String::from_utf8_lossy(&built.stderr)
            );
            let dir = split.join("play-v2");
            let mut game = common::alchemii();
            game.arg("play")
                .arg(dir.join(format!("alchemii-game{}", std::env::consts::DLL_SUFFIX)));
            assert_eq!(report_of(game, &dir, &disc), report, "split {tiers:?}");
        }

        if play && tiers.is_none() {
            let ir = common::module_text(&dir, "shard000");
            assert!(ir.contains("@play_bswap_v2i32"), "missing Play SIMD bswap");
            assert!(ir.contains("%watched_pages"), "missing watched_pages check");
            assert!(ir.contains("<2 x float>"), "missing <2 x float> SSA locals");
            assert!(
                !ir.contains("pprt_count_exact_float"),
                "inlined Play operations must omit per-operation counters"
            );
        }
    }
    assert_eq!(
        results[0], results[1],
        "Play codegen result differed from Exact"
    );
    assert_eq!(
        results[0], results[2],
        "compact Play v2 differed from Exact"
    );
    assert_eq!(
        results[0], results[3],
        "Play codegen by clang differed from Exact"
    );
}

#[test]
fn play_codegen_direct_calls_deep_recursion_and_loop_countdown_match_exact() {
    // Layout:
    // main:
    //   r1 = 0x8001_0000 (stack)
    //   r20 = 0x1234 (callee-saved sentinel across leaf calls)
    //   loop 10 times calling leaf_mul_add(r3, r4) -> r3 = r3 * 3 + r4
    //   call rec_sum(r3 = 100) -> 5050 (exceeds 64-frame host depth cap, testing depth bailout!)
    //   r3 = loop_acc + rec_sum + r20
    //   publish r3 and park
    let mut code = Vec::new();
    load_word(&mut code, 1, 0x8001_0000);
    load_word(&mut code, 20, 0x1234);
    code.extend([
        d(14, 3, 0, 1),   // li r3, 1
        d(14, 4, 0, 2),   // li r4, 2
        d(14, 21, 0, 10), // li r21, 10
        mtspr(21, 9),     // mtctr r21
    ]);
    let loop_head = code.len();
    let call_leaf = code.len();
    code.push(0); // patched: bl leaf_mul_add
    let loop_back = code.len();
    code.push(0); // patched: bdnz loop_head
    code.extend([
        d(14, 22, 3, 0),  // mr r22, r3
        d(14, 3, 0, 100), // li r3, 100 (deep recursion > 64!)
    ]);
    let call_rec = code.len();
    code.push(0); // patched: bl rec_sum
    code.extend([
        x(3, 3, 22, 266, false), // add r3, r3, r22
        x(3, 3, 20, 266, false), // add r3, r3, r20
        mtspr(3, 8),             // publish result in LR
        0x4800_0000,             // park
    ]);

    // Acyclic small leaf: r3 = r3 * 3 + r4; blr
    let leaf_fn = code.len();
    code.extend([
        d(7, 3, 3, 3),          // mulli r3, r3, 3
        x(3, 3, 4, 266, false), // add r3, r3, r4
        0x4e80_0020,            // blr
    ]);

    // Recursive function (SCC cycle): rec_sum(n): if n == 0 return 0; else return n + rec_sum(n - 1)
    let rec_fn = code.len();
    code.extend([
        d(11, 0, 3, 0),         // cmpwi r3, 0
        0x4082_0008,            // bne +8
        0x4e80_0020,            // blr (r3 == 0)
        d(37, 1, 1, -16),       // stwu r1, -16(r1)
        x(0, 8, 0, 339, false), // mflr r0 (mfspr r0, 8)
        d(36, 0, 1, 20),        // stw r0, 20(r1)
        d(36, 3, 1, 8),         // stw r3, 8(r1)
        d(14, 3, 3, -1),        // addi r3, r3, -1
    ]);
    let rec_self_call = code.len();
    code.push(0); // patched: bl rec_sum
    code.extend([
        d(32, 4, 1, 8),         // lwz r4, 8(r1)
        x(3, 3, 4, 266, false), // add r3, r3, r4
        d(32, 0, 1, 20),        // lwz r0, 20(r1)
        mtspr(0, 8),            // mtlr r0
        d(14, 1, 1, 16),        // addi r1, r1, 16
        0x4e80_0020,            // blr
    ]);

    code[call_leaf] = branch(call_leaf, leaf_fn, true);
    // bdnz loop_head: opcode 16, BO=16 (dec CTR, branch if != 0), BI=0
    let delta = ((loop_head as isize - loop_back as isize) * 4) as i32;
    code[loop_back] = (16 << 26) | (16 << 21) | ((delta as u32) & 0xfffc);
    code[call_rec] = branch(call_rec, rec_fn, true);
    code[rec_self_call] = branch(rec_self_call, rec_fn, true);

    let temp = Scratch::new();
    let root = temp.path();
    let disc = root.join("calls.iso");
    fs::write(&disc, common::fixture(root, &code, &[]).iso).unwrap();
    let out = root.join("out");

    for (flag, subdir) in [
        (None, ""),
        (Some("--fast-float"), "fast-float"),
        (Some("--play"), "play-v2"),
    ] {
        let mut build = common::alchemii();
        build
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(root.join("library"))
            .arg("--register");
        if let Some(flag) = flag {
            build.arg(flag);
        }
        let built = build.output().unwrap();
        assert!(
            built.status.success(),
            "flag={flag:?}: {}",
            String::from_utf8_lossy(&built.stderr)
        );
        let dir = out.join(subdir);
        assert_eq!(
            normal_report(&dir, &disc)["lr"].as_u64().unwrap(),
            2 * 3u64.pow(10) - 1 + 5050 + 0x1234,
            "flag={flag:?}"
        );
        let ir = common::module_text(&dir, "shard000");
        let v2 = flag == Some("--play");
        assert_eq!(
            ir.contains("call i32 @alchemii_play_f"),
            v2,
            "flag={flag:?}"
        );
        if v2 {
            assert!(
                ir.contains("attributes #3 = { inlinehint nounwind }"),
                "expected inlinehint attribute for small leaves"
            );
            assert!(
                ir.contains("depth_bail:"),
                "expected SCC stack depth guard on recursive function"
            );
        }
    }
    // Every region compact (spec 05c §8 item 1): the same calls, recursion past the depth
    // limit and loop countdown, through the shared call helper.
    let compact = root.join("compact");
    let built = common::alchemii()
        .arg("build")
        .arg(&disc)
        .arg("--out")
        .arg(&compact)
        .arg("--storage")
        .arg(root.join("library-compact"))
        .args(["--play", "--play-tiers", "compact"])
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let dir = compact.join("play-v2");
    assert_eq!(
        normal_report(&dir, &disc)["lr"].as_u64().unwrap(),
        2 * 3u64.pow(10) - 1 + 5050 + 0x1234,
        "compact"
    );
    let ir = common::module_text(&dir, "shard000");
    assert!(ir.contains("call i32 @play_compact_call("), "compact calls");
    assert!(ir.contains("depth_bail:"), "compact depth guard");
    let list = common::alchemii()
        .args(["library", "--storage"])
        .arg(root.join("library"))
        .output()
        .unwrap();
    assert!(list.status.success());
    let list = String::from_utf8(list.stdout).unwrap();
    assert_eq!(list.lines().count(), 3, "{list}");
    assert!(
        list.contains("+fast-float") && list.contains("+play-v2"),
        "{list}"
    );
}

/// Regression test for direct-called `mtmsr` leaves (`OSDisableInterrupts` /
/// `OSRestoreInterrupts` pattern) and non-EE `mtmsr` aborts inside Play mode.
#[test]
fn play_codegen_mtmsr_leaf_and_non_ee_abort_match_exact() {
    let disable_off = 0x80u32;
    let restore_off = 0x98u32;
    let mut code = vec![0x6000_0000u32; 0x30]; // nop padding

    // Main at base:
    let main: [u32; 16] = [
        // r20 = disable_interrupts()
        0x4800_0001 | disable_off, // bl disable_off
        0x7c74_1b78,               // mr r20, r3
        // r21 = mfmsr() (should have EE cleared)
        0x7ea0_00a6, // mfmsr r21
        // restore_interrupts(r20)
        0x7e83_a378,                      // mr r3, r20
        0x4800_0001 | (restore_off - 16), // bl restore_off
        // r22 = mfmsr() (should have EE restored)
        0x7ec0_00a6, // mfmsr r22
        // Toggle MSR_FP via restore_interrupts (forces the non-EE abort path).
        0x6ac3_2000,                      // xori r3, r22, 0x2000 (toggle FP)
        0x4800_0001 | (restore_off - 28), // bl restore_off
        0x7ee0_00a6,                      // mfmsr r23
        // Mix results into r3:
        0x7ea3_b278, // xor r3, r21, r22
        0x7c63_ba78, // xor r3, r3, r23
        0x7c63_a214, // add r3, r3, r20
        0x3920_0000, // li r9, 0
        0x3940_0000, // li r10, 0
        mtspr(3, 8), // publish result in LR
        0x4800_0000, // park
    ];
    for (i, &w) in main.iter().enumerate() {
        code[i] = w;
    }

    // disable_interrupts at base + 0x80 (index 32):
    //   mfmsr r3
    //   rlwinm r4, r3, 0, 17, 15  (clear bit 16 = MSR_EE = 0x8000)
    //   mtmsr r4
    //   blr
    code[32] = 0x7c60_00a6; // mfmsr r3
    code[33] = 0x5464_045e; // rlwinm r4, r3, 0, 17, 15
    code[34] = 0x7c80_0124; // mtmsr r4
    code[35] = 0x4e80_0020; // blr

    // restore_interrupts at base + 0x98 (index 38):
    //   mtmsr r3
    //   blr
    code[38] = 0x7c60_0124; // mtmsr r3
    code[39] = 0x4e80_0020; // blr

    let root = Scratch::new();
    let fixture = fixture_with_data_address(root.path(), &code, &[], 0x8000_4000);
    let disc = root.path().join("disc.iso");
    fs::write(&disc, &fixture.iso).unwrap();

    let mut results = Vec::new();
    for (name, play, tiers) in common::NAMED_PLAY_BUILDS {
        let out = root.path().join(name);
        let mut build = common::alchemii();
        build
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(root.path().join("library"));
        if play {
            build.arg("--play");
            if let Some(policy) = tiers {
                build.args(["--play-tiers", policy]);
            }
        }
        let built = build.output().unwrap();
        assert!(
            built.status.success(),
            "play={play}: {}",
            String::from_utf8_lossy(&built.stderr)
        );
        let dir = if play {
            out.join("play-v2")
        } else {
            out.clone()
        };
        results.push(normal_report(&dir, &disc)["lr"].as_u64().unwrap());
    }
    assert_eq!(results[0], results[1], "Play mtmsr differed from Exact");
    assert_eq!(
        results[0], results[2],
        "compact Play v2 differed from Exact"
    );
}

/// `rfi` used as a jump in direct Play functions. A function sets SRR0 to another function
/// and SRR1 to the MSR it runs with, then `rfi`: Play v2 continues at the target in
/// translated code, and the target's `blr` returns to the original caller. Another sets SRR0
/// to its own return address (`rfi` as a return into the middle of the caller), and one
/// toggles MSR[FP] on the way, which returns to dispatch as before. Registers must equal the
/// exact build's, and `--stats` must show both paths.
#[test]
fn play_v2_rfi_continues_at_its_target_and_matches_exact() {
    let (jump, toggle, back, target, park) = (32usize, 48usize, 64usize, 80usize, 96usize);
    let target_address = common::ENTRY + 4 * target as u32;
    let mut code = vec![0x6000_0000u32; 0x68];
    let main = [
        d(14, 5, 0, 1),          // li r5, 1
        branch(1, target, true), // bl target (makes it a function entry)
        branch(2, jump, true),   // bl jump: rfi to target, which returns here
        branch(3, jump, true),   // bl jump
        d(14, 5, 5, 0x100),      // addi r5, r5, 0x100
        branch(5, toggle, true), // bl toggle: rfi to target with MSR[FP] toggled
        0x7ee0_00a6,             // mfmsr r23
        branch(7, back, true),   // bl back: rfi to the next instruction
        d(14, 5, 5, 0x1000),     // addi r5, r5, 0x1000
        x(23, 3, 5, 316, false), // xor r3, r23, r5
        x(3, 3, 6, 316, false),  // xor r3, r3, r6
        x(3, 3, 7, 316, false),  // xor r3, r3, r7
        x(3, 3, 8, 316, false),  // xor r3, r3, r8
        mtspr(3, 8),             // publish the result in LR
        branch(14, park, false), // b park
    ];
    code[..main.len()].copy_from_slice(&main);
    let set_target = [
        d(15, 4, 0, (target_address >> 16) as i32), // lis r4, target@h
        d(24, 4, 4, (target_address & 0xffff) as i32), // ori r4, r4, target@l
        mtspr(4, 26),                               // mtsrr0 r4
    ];
    let mut jump_body = vec![0x7c60_00a6, mtspr(3, 27)]; // mfmsr r3; mtsrr1 r3
    jump_body.extend(set_target);
    jump_body.extend([d(14, 6, 6, 1), 0x4c00_0064]); // addi r6, r6, 1; rfi
    code[jump..jump + jump_body.len()].copy_from_slice(&jump_body);
    // mfmsr r3; xori r3, r3, MSR[FP]; mtsrr1 r3
    let mut toggle_body = vec![0x7c60_00a6, 0x6863_2000, mtspr(3, 27)];
    toggle_body.extend(set_target);
    toggle_body.extend([d(14, 6, 6, 0x10), 0x4c00_0064]); // addi r6, r6, 16; rfi
    code[toggle..toggle + toggle_body.len()].copy_from_slice(&toggle_body);
    let back_body = [
        0x7c88_02a6,    // mflr r4
        mtspr(4, 26),   // mtsrr0 r4
        0x7c60_00a6,    // mfmsr r3
        mtspr(3, 27),   // mtsrr1 r3
        d(14, 8, 8, 5), // addi r8, r8, 5
        0x4c00_0064,    // rfi
    ];
    code[back..back + back_body.len()].copy_from_slice(&back_body);
    let target_body = [d(14, 5, 5, 3), d(14, 7, 7, 1), 0x4e80_0020]; // addi; addi; blr
    code[target..target + target_body.len()].copy_from_slice(&target_body);
    code[park] = 0x4800_0000; // b .

    let root = Scratch::new();
    let fixture = fixture_with_data_address(root.path(), &code, &[], 0x8000_4000);
    let disc = root.path().join("disc.iso");
    fs::write(&disc, &fixture.iso).unwrap();

    let mut results = Vec::new();
    for (name, play, tiers) in common::NAMED_PLAY_BUILDS {
        let out = root.path().join(name);
        let mut build = common::alchemii();
        build
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(root.path().join("library"));
        if play {
            build.arg("--play");
            if let Some(policy) = tiers {
                build.args(["--play-tiers", policy]);
            }
        }
        let built = build.output().unwrap();
        let log = String::from_utf8_lossy(&built.stderr);
        assert!(built.status.success(), "play={play}: {log}");
        let dir = if play {
            out.join("play-v2")
        } else {
            out.clone()
        };
        if play {
            let sites = log
                .lines()
                .find_map(|line| line.strip_prefix("play v2 rfi: "))
                .and_then(|rest| rest.split(' ').next()?.parse::<u32>().ok())
                .unwrap_or_else(|| panic!("no rfi report: {log}"));
            assert_eq!(sites, 3, "{log}");
            let run = Command::new(dir.join("alchemii-game"))
                .current_dir(&dir)
                .arg(&disc)
                .args(["--headless", "--max-cycles", "8192", "--stats"])
                .output()
                .unwrap();
            let stats = String::from_utf8_lossy(&run.stderr);
            assert!(run.status.success(), "{stats}");
            let line = stats
                .lines()
                .find(|line| line.starts_with("play_rfi_inline="))
                .unwrap_or_else(|| panic!("no rfi statistics: {stats}"));
            assert!(
                line.starts_with("play_rfi_inline=3 play_rfi_unwound=1 ")
                    && line.contains(" Msr=1 ")
                    && line.ends_with("play_rfi_msr_bits=0x00002000"),
                "{line}"
            );
        }
        let report = normal_report(&dir, &disc);
        results.push((
            report["lr"].as_u64().unwrap(),
            report["msr"].as_u64().unwrap(),
        ));
    }
    assert_eq!(results[0], results[1], "Play v2 differed from Exact");
    assert_eq!(
        results[0], results[2],
        "compact Play v2 differed from Exact"
    );
}

/// Direct Play functions go on in translated code through a `bctr` out of the function, whose
/// target returns to the original caller, and through calls to a function that starts in the
/// middle of its blocks, because its body lies before its entry. Registers must equal the
/// exact build's, and `--stats` must show that nothing went back to dispatch for them.
#[test]
fn play_v2_bctr_and_calls_to_later_blocks_match_exact() {
    let (jump, body, entry, park) = (32usize, 48usize, 64usize, 80usize);
    let entry_address = common::ENTRY + 4 * entry as u32;
    let mut code = vec![0x6000_0000u32; 0x58];
    let load_entry = [
        d(15, 4, 0, (entry_address >> 16) as i32), // lis r4, entry@h
        d(24, 4, 4, (entry_address & 0xffff) as i32), // ori r4, r4, entry@l
        mtspr(4, 9),                               // mtctr r4
    ];
    let mut main = vec![
        d(14, 5, 0, 1),         // li r5, 1
        d(14, 7, 0, 0x40),      // li r7, 0x40
        branch(2, entry, true), // bl entry: a later block of its function
        branch(3, jump, true),  // bl jump: bctr to entry, which returns here
        x(5, 7, 7, 316, false), // xor r7, r5, r7: both changed behind the bctr
    ];
    main.extend(load_entry);
    main.extend([
        0x4e80_0421,             // bctrl
        x(5, 3, 7, 316, false),  // xor r3, r5, r7
        x(3, 3, 6, 316, false),  // xor r3, r3, r6
        mtspr(3, 8),             // publish the result in LR
        branch(12, park, false), // b park
    ]);
    code[..main.len()].copy_from_slice(&main);
    code[jump..jump + 3].copy_from_slice(&load_entry);
    code[jump + 3] = d(14, 6, 6, 1); // addi r6, r6, 1
    code[jump + 4] = 0x4e80_0420; // bctr
    let body_code = [d(14, 5, 5, 0x100), d(14, 7, 7, 3), 0x4e80_0020]; // addi; addi; blr
    code[body..body + body_code.len()].copy_from_slice(&body_code);
    code[entry] = d(14, 6, 6, 0x10); // addi r6, r6, 16
    code[entry + 1] = branch(entry + 1, body, false); // b body
    code[park] = 0x4800_0000; // b .

    play_matches_exact_without_dispatch(&code);
}

/// Calls through the count register to a routine that the runtime may run itself (a byte copy)
/// enter its direct function as linked calls do, and do not return to dispatch.
#[test]
fn play_v2_looked_up_calls_enter_library_routines() {
    let (body, copy, park) = (4usize, 48usize, 64usize);
    let copy_address = common::ENTRY + 4 * copy as u32;
    let mut code = vec![0x6000_0000u32; 0x48];
    // The calls are in a function that main calls: only what returns to dispatch from within a
    // call is counted.
    code[0] = branch(0, body, true);
    code[1] = mtspr(7, 8); // publish the result in LR
    code[2] = branch(2, park, false);
    let mut main = vec![0x7e88_02a6]; // mflr r20
    load_word(&mut main, 10, 0x8000_4000);
    load_word(&mut main, 11, 0x5a3c_7e91);
    main.push(d(36, 11, 10, 0)); // stw r11, 0(r10)
    main.push(d(36, 11, 10, 4));
    let call = |main: &mut Vec<u32>, to: i32, from: i32, bytes: i32, linked: bool| {
        main.extend([d(14, 3, 10, to), d(14, 4, 10, from), d(14, 5, 0, bytes)]);
        if linked {
            main.push(branch(body + main.len(), copy, true));
        } else {
            load_word(main, 12, copy_address);
            main.extend([mtspr(12, 9), 0x4e80_0421]); // mtctr r12; bctrl
        }
    };
    call(&mut main, 8, 1, 7, true);
    call(&mut main, 16, 2, 13, false);
    call(&mut main, 0x40, 0, 0x20, false);
    main.extend([
        d(32, 7, 10, 0x58),     // lwz r7, 0x58(r10)
        d(32, 8, 10, 0x50),     // lwz r8, 0x50(r10)
        x(7, 7, 8, 266, false), // add r7, r7, r8
        x(7, 7, 6, 266, false), // add r7, r7, r6
        mtspr(20, 8),           // mtlr r20
        0x4e80_0020,
    ]);
    assert!(body + main.len() <= copy, "{}", main.len());
    code[body..body + main.len()].copy_from_slice(&main);
    // More than three blocks, so that the routine has a direct function.
    let routine = [
        d(11, 0, 5, 0),     // cmpwi r5, 0
        bc_to(12, 2, 1, 8), // beq out
        d(14, 6, 3, -1),    // addi r6, r3, -1
        d(14, 7, 4, -1),    // addi r7, r4, -1
        mtspr(5, 9),        // mtctr r5
        d(35, 8, 7, 1),     // lbzu r8, 1(r7)
        d(39, 8, 6, 1),     // stbu r8, 1(r6)
        bc_to(16, 0, 7, 5), // bdnz
        0x4e80_0020,        // out: blr
    ];
    code[copy..copy + routine.len()].copy_from_slice(&routine);
    code[park] = 0x4800_0000; // b .
    play_matches_exact_without_dispatch(&code);
}

/// Builds `code` in each variant and compares what it leaves in LR. Direct functions must
/// not return to dispatch for a branch or call.
#[track_caller]
fn play_matches_exact_without_dispatch(code: &[u32]) {
    let root = Scratch::new();
    let fixture = fixture_with_data_address(root.path(), code, &[], 0x8000_4000);
    let disc = root.path().join("disc.iso");
    fs::write(&disc, &fixture.iso).unwrap();

    let mut results = Vec::new();
    for (name, play, tiers) in common::NAMED_PLAY_BUILDS {
        let out = root.path().join(name);
        let mut build = common::alchemii();
        build
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(root.path().join("library"));
        if play {
            build.arg("--play");
            if let Some(policy) = tiers {
                build.args(["--play-tiers", policy]);
            }
        }
        let built = build.output().unwrap();
        let log = String::from_utf8_lossy(&built.stderr);
        assert!(built.status.success(), "play={play}: {log}");
        let dir = if play {
            out.join("play-v2")
        } else {
            out.clone()
        };
        if play && tiers.is_none() {
            let run = Command::new(dir.join("alchemii-game"))
                .current_dir(&dir)
                .arg(&disc)
                .args(["--headless", "--max-cycles", "8192", "--stats"])
                .output()
                .unwrap();
            let stats = String::from_utf8_lossy(&run.stderr);
            assert!(run.status.success(), "{stats}");
            for cause in ["ExternalBranch", "IndirectCall", "IneligibleCallee"] {
                let line = format!("play_unwind_{cause}=0");
                assert!(stats.lines().any(|found| found == line), "{line}: {stats}");
            }
        }
        let report = normal_report(&dir, &disc);
        results.push(report["lr"].as_u64().unwrap());
    }
    assert_ne!(results[0], 0);
    assert_eq!(results[0], results[1], "Play v2 differed from Exact");
    assert_eq!(
        results[0], results[2],
        "compact Play v2 differed from Exact"
    );
}

/// `isync` inside a direct Play function: Play v2 runs it in the runtime and continues at the
/// next instruction in translated code when dispatch would enter it directly. Registers must
/// equal the exact build's, and `--stats` must show the `isync` continued.
#[test]
fn play_v2_isync_continues_at_the_next_instruction_and_matches_exact() {
    let (function, park) = (32usize, 64usize);
    let mut code = vec![0x6000_0000u32; 0x48];
    let main = [
        d(14, 5, 0, 1),            // li r5, 1
        branch(1, function, true), // bl function
        branch(2, function, true), // bl function
        d(14, 5, 5, 0x100),        // addi r5, r5, 0x100
        x(5, 3, 6, 316, false),    // xor r3, r5, r6
        mtspr(3, 8),               // publish the result in LR
        branch(6, park, false),    // b park
    ];
    code[..main.len()].copy_from_slice(&main);
    let body = [
        d(14, 6, 6, 1),    // addi r6, r6, 1
        0x4c00_012c,       // isync
        d(14, 6, 6, 0x10), // addi r6, r6, 16
        0x4c00_012c,       // isync
        d(14, 5, 5, 2),    // addi r5, r5, 2
        0x4e80_0020,       // blr
    ];
    code[function..function + body.len()].copy_from_slice(&body);
    code[park] = 0x4800_0000; // b .

    let root = Scratch::new();
    let fixture = fixture_with_data_address(root.path(), &code, &[], 0x8000_4000);
    let disc = root.path().join("disc.iso");
    fs::write(&disc, &fixture.iso).unwrap();

    let mut results = Vec::new();
    for (name, play, tiers) in common::NAMED_PLAY_BUILDS {
        let out = root.path().join(name);
        let mut build = common::alchemii();
        build
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(root.path().join("library"));
        if play {
            build.arg("--play");
            if let Some(policy) = tiers {
                build.args(["--play-tiers", policy]);
            }
        }
        let built = build.output().unwrap();
        let log = String::from_utf8_lossy(&built.stderr);
        assert!(built.status.success(), "play={play}: {log}");
        let dir = if play {
            out.join("play-v2")
        } else {
            out.clone()
        };
        if play {
            let sites = log
                .lines()
                .find_map(|line| line.strip_prefix("play v2 isync: "))
                .and_then(|rest| rest.split(' ').next()?.parse::<u32>().ok())
                .unwrap_or_else(|| panic!("no isync report: {log}"));
            assert_eq!(sites, 2, "{log}");
            let run = Command::new(dir.join("alchemii-game"))
                .current_dir(&dir)
                .arg(&disc)
                .args(["--headless", "--max-cycles", "8192", "--stats"])
                .output()
                .unwrap();
            let stats = String::from_utf8_lossy(&run.stderr);
            assert!(run.status.success(), "{stats}");
            let line = stats
                .lines()
                .find(|line| line.starts_with("play_isync_inline="))
                .unwrap_or_else(|| panic!("no isync statistics: {stats}"));
            assert!(
                line.starts_with("play_isync_inline=4 play_isync_unwound=0 "),
                "{line}"
            );
            assert!(
                stats
                    .lines()
                    .any(|line| line.starts_with("dispatch_lookups=")),
                "{stats}"
            );
        }
        let report = normal_report(&dir, &disc);
        results.push(report["lr"].as_u64().unwrap());
    }
    assert_eq!(results[0], results[1], "Play v2 differed from Exact");
    assert_eq!(
        results[0], results[2],
        "compact Play v2 differed from Exact"
    );
    assert_eq!(results[0], (1 + 4 + 0x100) ^ 0x22);
}

/// Store-multiple and load-multiple in direct Play run as one checked span: after a store
/// and a load of whole ranges, one word, 24 registers, and a range that fits the last bytes of
/// main memory exactly, then misaligned ranges, which take an alignment interrupt without
/// touching memory. Registers and memory must equal the exact build's.
#[test]
fn play_v2_multiple_register_transfers_match_exact_at_memory_edges() {
    const RLWINM_R3_5: u32 = (21 << 26) | (3 << 21) | (3 << 16) | (5 << 11) | (31 << 1);
    let data_address = 0x8000_4000;
    let mfspr = |register, spr: u32| x(register, spr & 31, spr >> 5, 339, false);
    let handler = [
        mfspr(10, 26),    // mfspr r10, SRR0
        d(14, 10, 10, 4), // skip the faulting instruction
        mtspr(10, 26),
        d(14, 13, 13, 1), // count the faults in r13
        0x4c00_0064,      // rfi
    ];
    let mut code = Vec::new();
    load_word(&mut code, 4, data_address);
    for vector in [0x8000_0300, 0x8000_0600] {
        load_word(&mut code, 5, vector);
        for (index, word) in handler.into_iter().enumerate() {
            load_word(&mut code, 6, word);
            code.push(d(36, 6, 5, 4 * index as i32)); // stw r6, 4*index(r5)
        }
        code.push(x(0, 0, 5, 982, false)); // icbi 0,r5
    }
    code.push(0x4c00_012c); // isync
    let call_body = code.len();
    code.push(0); // patched: bl body
    let call_alone = code.len();
    code.push(0); // patched: bl alone
    code.extend([mtspr(3, 8), d(24, 13, 1, 0), 0x4800_0000]); // lr = r3, sp = r13, park

    // A function whose only memory operations are multiple-register transfers.
    let alone = code.len();
    code.extend([
        d(14, 30, 0, 0x111),
        d(14, 31, 0, 0x222),
        d(47, 30, 4, 200), // stmw r30, 200(r4)
        d(14, 30, 0, 0),
        d(14, 31, 0, 0),
        d(46, 30, 4, 200), // lmw r30, 200(r4)
        x(3, 3, 30, 266, false),
        RLWINM_R3_5,
        x(3, 3, 31, 266, false),
        0x4e80_0020,
    ]);
    code[call_alone] = branch(call_alone, alone, true);

    let mut body = Vec::new();
    let fold = |body: &mut Vec<u32>, register: u32| {
        body.extend([RLWINM_R3_5, x(3, 3, register, 266, false)]);
    };
    let fill = |body: &mut Vec<u32>, range: std::ops::RangeInclusive<u32>, salt: u32| {
        for register in range {
            body.push(d(
                14,
                register,
                0,
                ((register * 0x0505 + salt) & 0x7fff) as i32,
            ));
        }
    };
    let clear = |body: &mut Vec<u32>, range: std::ops::RangeInclusive<u32>| {
        for register in range {
            body.push(d(14, register, 0, 0));
        }
    };
    body.push(d(14, 3, 0, 0));
    // Eighteen registers, stored and loaded back inside one hoisted group.
    fill(&mut body, 14..=31, 0x1234);
    body.push(d(47, 14, 4, 0)); // stmw r14, 0(r4)
    clear(&mut body, 14..=31);
    body.push(d(46, 14, 4, 0)); // lmw r14, 0(r4)
    for register in 14..=31 {
        fold(&mut body, register);
    }
    // A single register.
    body.push(d(14, 31, 0, 0x4d2));
    body.push(d(47, 31, 4, 64)); // stmw r31, 64(r4)
    body.extend([d(14, 31, 0, 0), d(46, 31, 4, 64), d(32, 5, 4, 64)]); // lmw r31; lwz r5
    fold(&mut body, 31);
    fold(&mut body, 5);
    // Twenty-four registers, with the base register outside the range.
    fill(&mut body, 8..=31, 0x0707);
    body.push(d(47, 8, 4, 128)); // stmw r8, 128(r4)
    clear(&mut body, 8..=31);
    body.push(d(46, 8, 4, 128)); // lmw r8, 128(r4)
    for register in 8..=31 {
        fold(&mut body, register);
    }
    body.push(d(14, 13, 0, 0)); // faults are counted from here
    // The last bytes of main memory: four registers fit exactly.
    load_word(&mut body, 5, 0x817f_fff0);
    fill(&mut body, 28..=31, 0x0a0a);
    body.push(d(47, 28, 5, 0)); // stmw r28, 0(r5)
    clear(&mut body, 28..=31);
    body.push(d(46, 28, 5, 0)); // lmw r28, 0(r5)
    for register in 28..=31 {
        fold(&mut body, register);
    }
    // Misaligned ranges take the interrupt and leave memory as it was.
    fill(&mut body, 27..=31, 0x0b0b);
    body.push(d(47, 27, 5, 2)); // stmw r27, 2(r5): the handler skips it
    for (register, offset) in [(6, 0), (8, 4), (9, 8), (11, 12)] {
        body.push(d(32, register, 5, offset)); // lwz: what the stores left
    }
    for register in [6, 8, 9, 11] {
        fold(&mut body, register);
    }
    fill(&mut body, 27..=31, 0x0c0c);
    body.push(d(46, 27, 5, 2)); // lmw r27, 2(r5): the handler skips it
    for register in 27..=31 {
        fold(&mut body, register);
    }
    fold(&mut body, 13);
    body.push(0x4e80_0020); // blr

    let body_start = code.len();
    code.extend(body);
    code[call_body] = branch(call_body, body_start, true);

    let temp = Scratch::new();
    let root = temp.path();
    let disc = root.join("play.iso");
    fs::write(
        &disc,
        fixture_with_data_address(root, &code, &[0; 512], data_address).iso,
    )
    .unwrap();
    let out = root.join("out");

    let mut results = Vec::new();
    for (play, tiers) in common::PLAY_BUILDS {
        let mut build = common::alchemii();
        build
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(root.join("library"));
        if play {
            build.arg("--play");
            if let Some(policy) = tiers {
                build.args(["--play-tiers", policy]);
            }
        }
        let built = build.output().unwrap();
        assert!(
            built.status.success(),
            "play={play}: {}",
            String::from_utf8_lossy(&built.stderr)
        );
        let dir = if play {
            out.join("play-v2")
        } else {
            out.clone()
        };
        let report = normal_report(&dir, &disc);
        results.push((
            report["lr"].as_u64().unwrap(),
            report["sp"].as_u64().unwrap(),
        ));
        if play && tiers.is_none() {
            let ir = common::module_text(&dir, "shard000");
            assert!(
                ir.contains("hg_fast"),
                "multiple transfers did not form groups"
            );
            assert!(
                ir.contains("@pprt_store_multiple") && ir.contains("@pprt_load_multiple"),
                "the fallback keeps the helpers"
            );
        }
    }
    assert_eq!(results[0].1, 2, "the exact build takes both interrupts");
    assert_eq!(results[0], results[1], "Play v2 differed from Exact");
    assert_eq!(
        results[0], results[2],
        "compact Play v2 differed from Exact"
    );
}

/// Exercise the body after installing the FP controls, and publish success only after
/// every guest-side bit comparison. A failing comparison parks at that instruction.
fn check_float_body(mut data: Vec<u8>, body: Vec<u32>) {
    let temp = Scratch::new();
    let root = temp.path();
    let mut code = Vec::new();
    load_word(&mut code, 4, 0x8000_4000);
    load_word(&mut code, 5, alchemii_ppc::HID2_PSE);
    code.extend([mtspr(5, 920), 0x7c00_00a6, d(24, 0, 0, 0x2000), 0x7c00_0124]);
    let call = code.len();
    code.extend([branch(call, call + 3, true), d(14, 1, 0, 42), 0x4800_0000]);
    code.extend(body);
    code.push(0x4e80_0020);
    data.resize(256, 0);
    let disc = root.join("disc.iso");
    fs::write(
        &disc,
        fixture_with_data_address(root, &code, &data, 0x8000_4000).iso,
    )
    .unwrap();
    let out = root.join("out");
    for (play, tiers) in common::PLAY_BUILDS {
        let mut cmd = common::alchemii();
        cmd.arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(root.join("library"));
        if play {
            cmd.arg("--play");
            if let Some(policy) = tiers {
                cmd.args(["--play-tiers", policy]);
            }
        }
        let built = cmd.output().unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let dir = if play {
            out.join("play-v2")
        } else {
            out.clone()
        };
        let report = normal_report(&dir, &disc);
        assert_eq!(report["sp"], 42, "play={play}, pc={}", report["pc"]);
    }
}

fn expect_word(code: &mut Vec<u32>, offset: i32, expected: u32) {
    load_word(code, 11, expected);
    code.extend([d(32, 10, 4, offset), x(0, 10, 11, 0, false), 0x4082_0000]);
}

/// A word holding a signalling NaN's quiet bit (`quiet`): 0x0008_0000 in a double's high
/// word, 0x0040_0000 in a single. Native Play may set that bit (05 §10.2.2).
fn expect_nan_word(code: &mut Vec<u32>, offset: i32, expected: u32, quiet: u32) {
    // rlwinm r10, r10, 0, bit + 1, bit - 1: clear the quiet bit
    let bit = quiet.leading_zeros();
    load_word(code, 11, expected);
    code.extend([
        d(32, 10, 4, offset),
        (21 << 26) | (10 << 21) | (10 << 16) | ((bit + 1) << 6) | ((bit - 1) << 1),
        x(0, 10, 11, 0, false),
        0x4082_0000,
    ]);
}

#[test]
fn floating_helper_preserves_pending_cr_and_unrelated_registers() {
    let data = [1.5f32, 2.25, 7.0].map(f32::to_be_bytes).concat();
    let mut code = vec![
        d(48, 1, 4, 0),
        d(48, 2, 4, 4),
        d(48, 9, 4, 8),
        d(14, 6, 0, 91),
        d(11, 0, 6, 91),            // cmpwi cr0,r6,91
        ps(59, 1, 1, 2, 0, 21) | 1, // fadds. f1,f1,f2 writes CR1
        0x4082_0000,                // preserve CR0[EQ] across the helper
        d(52, 1, 4, 32),
        d(52, 9, 4, 36),
        d(36, 6, 4, 40),
    ];
    expect_word(&mut code, 32, 3.75f32.to_bits());
    expect_word(&mut code, 36, 7.0f32.to_bits());
    expect_word(&mut code, 40, 91);
    check_float_body(data, code);
}

/// `fnmadd` and `fnmsub` negate the rounded result, so an exact cancellation gives -0. A host
/// instruction that negates the operands instead gives +0.
#[test]
fn negated_fused_results_keep_the_sign_of_zero() {
    const NMSUB: u32 = 30;
    const NMADD: u32 = 31;
    let zero = 0f32;
    let tiny = f32::from_bits(0x2912_7800);
    // The operation, its operands a, c and b, and the result's bits.
    let cases = [
        (NMSUB, [-zero, tiny, -zero], -zero),
        (NMSUB, [1.5, 2., 3.], -zero),
        (NMSUB, [-zero, 2., zero], zero),
        (NMSUB, [2., 3., 1.], -5.),
        (NMADD, [zero, tiny, -zero], -zero),
        (NMADD, [1.5, 2., -3.], -zero),
        (NMADD, [-zero, 2., -zero], zero),
        (NMADD, [2., 3., 1.], -7.),
    ];
    let mut data = Vec::new();
    let mut code = Vec::new();
    for (n, (xo, operands, result)) in cases.into_iter().enumerate() {
        let at = 12 * n as i32;
        for (register, operand) in operands.into_iter().enumerate() {
            data.extend(operand.to_be_bytes());
            code.push(d(48, 1 + register as u32, 4, at + 4 * register as i32));
        }
        let bits = result.to_bits();
        // Single, and both lanes of a pair.
        code.extend([
            ps(59, 5, 1, 3, 2, xo),
            d(52, 5, 4, 96),
            ps(4, 6, 1, 3, 2, xo),
            d(52, 6, 4, 100),
            ps(4, 7, 6, 6, 0, 624), // ps_merge11
            d(52, 7, 4, 104),
            ps(63, 8, 1, 3, 2, xo),
            d(54, 8, 4, 112),
        ]);
        for offset in [96, 100, 104] {
            expect_word(&mut code, offset, bits);
        }
        let wide = f64::from(result).to_bits();
        expect_word(&mut code, 112, (wide >> 32) as u32);
        expect_word(&mut code, 116, wide as u32);
    }
    check_float_body(data, code);
}

#[test]
fn fpscr_writes_recheck_rounding_and_exception_enables() {
    // 1 + 3/4 ulp rounds up in nearest mode, down in toward-zero mode.
    let data = [1.0f32, 3.0 / 33554432.0].map(f32::to_be_bytes).concat();
    let mut code = vec![
        d(48, 1, 4, 0),
        d(48, 2, 4, 4),
        ps(59, 3, 1, 2, 0, 21),
        63 << 26 | 31 << 21 | 38 << 1, // mtfsb1 31: round toward zero
        ps(59, 4, 1, 2, 0, 21),
        d(52, 3, 4, 32),
        d(52, 4, 4, 36),
    ];
    expect_word(&mut code, 32, 0x3f80_0001);
    expect_word(&mut code, 36, 0x3f80_0000);
    code.extend([
        63 << 26 | 31 << 21 | 70 << 1, // mtfsb0 31: nearest
        d(48, 1, 4, 0),
        d(48, 2, 4, 8), // zero
        ps(59, 3, 1, 1, 0, 21),
        63 << 26 | 27 << 21 | 38 << 1, // mtfsb1 27: enable divide by zero
        ps(59, 4, 3, 2, 0, 18),        // fdivs sets ZX and FEX
        63 << 26 | 7 << 21 | 583 << 1, // mffs f7
        d(54, 7, 4, 48),
        d(32, 10, 4, 52),
    ]);
    load_word(&mut code, 11, 0x4400_0000);
    code.extend([x(10, 10, 11, 28, false), d(36, 10, 4, 56)]);
    expect_word(&mut code, 56, 0x4400_0000);
    check_float_body(data, code);
}

#[test]
fn paired_moves_merges_and_arithmetic_preserve_wide_operands() {
    let data = [
        0x4330_0000_8000_002au64,
        0x4330_0000_8000_0000,
        1.0f64.to_bits(),
        (2.0f64.powi(-24) + 2.0f64.powi(-55)).to_bits(),
    ]
    .map(u64::to_be_bytes)
    .concat();
    let mut code = vec![
        d(50, 1, 4, 0),
        d(50, 2, 4, 8),
        ps(4, 3, 0, 1, 0, 72),  // ps_mr
        ps(4, 4, 2, 3, 0, 528), // ps_merge00: (bias, bias+42)
        ps(4, 5, 3, 4, 0, 20),  // ps_sub lane 0 = 42
        ps(4, 6, 4, 4, 0, 624), // ps_merge11: extract lane 1
        d(54, 3, 4, 32),
        d(54, 6, 4, 40),
        d(52, 5, 4, 48),
    ];
    expect_word(&mut code, 36, 0x8000_002a);
    expect_word(&mut code, 44, 0x8000_002a);
    expect_word(&mut code, 48, 42.0f32.to_bits());
    // The fused result uses the low bits of both wide operands even when the
    // destination aliases the multiplier. Rounding the operands first gives zero.
    code.extend([
        d(50, 7, 4, 16),
        ps(4, 3, 3, 4, 7, 28), // ps_msub f3,f3,f7,f4
        d(52, 3, 4, 60),
    ]);
    expect_word(&mut code, 60, 42.0f32.to_bits());
    // The sum rounds to a binary32 midpoint in f64, but its exact value lies
    // just above it. Rounding once to binary32 must select the upper neighbor.
    code.extend([
        d(50, 7, 4, 16),
        d(50, 8, 4, 24),
        ps(4, 7, 7, 8, 0, 21),
        d(52, 7, 4, 52),
    ]);
    expect_word(&mut code, 52, 0x3f80_0001);
    // Scalar single arithmetic must make the same one-round decision.
    code.extend([d(50, 7, 4, 16), ps(59, 7, 7, 8, 0, 21), d(52, 7, 4, 56)]);
    expect_word(&mut code, 56, 0x3f80_0001);
    check_float_body(data, code);
}

#[test]
fn scalar_writes_preserve_or_replace_the_second_lane_as_required() {
    let mut data = (1.0f64 + 2.0f64.powi(-40)).to_be_bytes().to_vec();
    data.extend(1.0f64.to_be_bytes());
    data.extend(1.0f32.to_be_bytes());
    let mut code = vec![
        d(50, 1, 4, 0),
        ps(4, 2, 1, 1, 0, 528), // a wide value in both lanes
        d(50, 2, 4, 8),         // lfd writes ps0 only
        d(48, 3, 4, 16),
        ps(4, 6, 2, 3, 0, 20), // ps1 still differs from 1 by 2^-40
        d(60, 6, 4, 32),
        ps(59, 2, 3, 3, 0, 21), // fadds writes both lanes with PSE enabled
        ps(4, 6, 2, 3, 0, 20),
        d(60, 6, 4, 40),
        ps(4, 2, 1, 1, 0, 528),
        d(14, 6, 0, 0),
        mtspr(6, 920),   // disable PSE
        d(48, 2, 4, 16), // lfs and fadds now leave the wide ps1 intact
        ps(59, 2, 2, 3, 0, 21),
        mtspr(5, 920), // restore PSE before reading ps1
        ps(4, 6, 2, 3, 0, 20),
        d(60, 6, 4, 48),
    ];
    for (offset, bits) in [
        (32, 0),
        (36, 2.0f32.powi(-40).to_bits()),
        (40, 1.0f32.to_bits()),
        (44, 1.0f32.to_bits()),
        (48, 1.0f32.to_bits()),
        (52, 2.0f32.powi(-40).to_bits()),
    ] {
        expect_word(&mut code, offset, bits);
    }
    check_float_body(data, code);
}

#[test]
fn floating_transfers_match_exact_rounding_and_signalling_nan_bits() {
    let mut data = 0x3ff0_0000_1800_0000u64.to_be_bytes().to_vec();
    data.extend(0x7f80_0123u32.to_be_bytes());
    let mut code = vec![
        d(50, 1, 4, 0),
        d(52, 1, 4, 32),
        d(60, 1, 4, 40),
        d(48, 2, 4, 8),
        d(54, 2, 4, 48),
        d(60, 2, 4, 56),
    ];
    expect_word(&mut code, 32, 0x3f80_0000); // stfs truncates
    expect_word(&mut code, 40, 0x3f80_0001); // float psq_st rounds finite values
    expect_nan_word(&mut code, 48, 0x7ff0_0024, 0x0008_0000);
    expect_word(&mut code, 52, 0x6000_0000);
    expect_nan_word(&mut code, 56, 0x7f80_0123, 0x0040_0000);
    // The producer has only a single-precision local. Cross a direct call before
    // reading f7 as raw double bits, exercising its caller-side flush as well.
    let at = code.len();
    code.extend([
        x(12, 8, 0, 339, false), // mflr r12
        d(48, 7, 4, 8),
        branch(at + 2, at + 5, true),
        mtspr(12, 8),
        branch(at + 4, at + 7, false),
        d(54, 7, 4, 64),
        0x4e80_0020,
    ]);
    expect_nan_word(&mut code, 64, 0x7ff0_0024, 0x0008_0000);
    expect_word(&mut code, 68, 0x6000_0000);
    check_float_body(data, code);
}

#[test]
fn paired_stores_of_wide_registers_round_each_lane_and_keep_nan_payloads() {
    let data = [
        0x7ff0_0024_6000_0000u64, // a signalling NaN with a payload
        0x3ff0_0000_1800_0000,    // rounds up to 1 + 2^-23
        0xfff0_0000_0000_0001,    // a NaN payload entirely below single precision
        0x7ff0_0000_0000_0000,    // infinity
        0x3730_0000_0000_0000,    // 2^-140, a single subnormal
        0xbff0_0000_0000_0000,    // -1
    ]
    .map(u64::to_be_bytes)
    .concat();
    let mut code = Vec::new();
    // ps_merge00 keeps both wide lanes, so each register is stored from double lanes.
    for (pair, store) in [(0, 64), (16, 72), (32, 80)] {
        code.extend([
            d(50, 1, 4, pair),
            d(50, 2, 4, pair + 8),
            ps(4, 3, 1, 2, 0, 528), // ps_merge00 f3,f1,f2
            d(60, 3, 4, store),     // psq_st f3, store(r4), 0, qr0
        ]);
    }
    expect_nan_word(&mut code, 64, 0x7f80_0123, 0x0040_0000);
    expect_word(&mut code, 68, 0x3f80_0001);
    expect_nan_word(&mut code, 72, 0xff80_0001, 0x0040_0000);
    expect_word(&mut code, 76, 0x7f80_0000);
    expect_word(&mut code, 80, 0x0000_0200);
    expect_word(&mut code, 84, 0xbf80_0000);
    check_float_body(data, code);
}

fn dispatch_fixture(root: &Path, code: &[u32]) -> std::path::PathBuf {
    let disc = root.join("dispatch.iso");
    fs::write(
        &disc,
        fixture_with_data_address(root, code, &[], 0x8010_0000).iso,
    )
    .unwrap();
    disc
}

#[test]
fn wasm_fused_arithmetic_uses_single_rounding() {
    let temp = Scratch::new();
    let root = temp.path();
    let mut code = Vec::new();
    load_word(&mut code, 4, 0x8000_4000);
    load_word(&mut code, 5, alchemii_ppc::HID2_PSE);
    code.extend([mtspr(5, 920), 0x7c00_00a6, d(24, 0, 0, 0x2000), 0x7c00_0124]);
    let call = code.len();
    code.extend([branch(call, call + 3, true), d(14, 1, 0, 42), 0x4800_0000]);
    // Keep the fused operations together. Store every result before checking
    // any of them so the single and paired inputs stay eligible for locals.
    let mut checks = Vec::new();
    let mut slot = 72;
    code.extend([d(48, 1, 4, 0), d(50, 4, 4, 48)]);
    for (xo, subtract, negative) in [
        (29, false, false),
        (28, true, false),
        (31, false, true),
        (30, true, true),
    ] {
        // The single product is a midpoint. Adding a tiny positive value
        // (or subtracting a negative one) must round it up, even through f64.
        let sign = if negative { 0x8000_0000 } else { 0 };
        let single = 0x3f80_1001 | sign;
        code.push(d(48, 2, 4, if subtract { 8 } else { 4 }));
        code.extend([ps(59, 3, 1, 2, 1, xo), d(52, 3, 4, slot)]);
        checks.push((slot, single));
        code.extend([ps(4, 3, 1, 2, 1, xo), d(60, 3, 4, slot + 4)]);
        checks.extend([(slot + 4, single), (slot + 8, single)]);
        // (1 + 2^-27)^2 - 1 keeps a 2^-54 term only with fused rounding.
        code.push(d(50, 5, 4, if subtract { 64 } else { 56 }));
        code.extend([ps(63, 3, 4, 5, 4, xo), d(54, 3, 4, slot + 16)]);
        let double = (2.0f64.powi(-26) + 2.0f64.powi(-54)).to_bits();
        checks.extend([
            (slot + 16, (double >> 32) as u32 | sign),
            (slot + 20, double as u32),
        ]);
        slot += 24;
    }
    code.extend([ps(4, 3, 1, 2, 1, 14), ps(4, 3, 1, 2, 1, 15)]);
    // Even three exact single inputs can round the wrong way through binary64.
    code.extend([
        d(48, 1, 4, 16),
        d(48, 2, 4, 20),
        d(48, 6, 4, 24),
        d(54, 6, 4, 40), // raw double use forces f6 wide in the region plan
        ps(59, 3, 1, 6, 2, 29),
        d(52, 3, 4, 28),
        ps(4, 3, 1, 6, 2, 29),
        d(60, 3, 4, 32),
    ]);
    for (offset, word) in checks {
        expect_word(&mut code, offset, word);
    }
    for offset in [28, 32, 36] {
        expect_word(&mut code, offset, 0x3f81_a2c9);
    }
    code.push(0x4e80_0020);
    let mut data = [
        1.0f32 + 2.0f32.powi(-12),
        2.0f32.powi(-80),
        -2.0f32.powi(-80),
    ]
    .map(f32::to_be_bytes)
    .concat();
    data.resize(16, 0);
    data.extend(
        [0x3f80_00adu32, 0x3c51_6325, 1.0f32.to_bits()]
            .map(u32::to_be_bytes)
            .concat(),
    );
    data.resize(48, 0);
    for x in [1.0 + 2.0f64.powi(-27), -1.0, 1.0] {
        data.extend(x.to_be_bytes());
    }
    data.resize(slot as usize, 0);
    let disc = root.join("fused.iso");
    fs::write(
        &disc,
        fixture_with_data_address(root, &code, &data, 0x8000_4000).iso,
    )
    .unwrap();
    let out = root.join("web");
    let native = root.join("native");
    let built = common::alchemii()
        .arg("build")
        .arg(&disc)
        .args(["--play", "--out"])
        .arg(&native)
        .arg("--storage")
        .arg(root.join("library"))
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    assert_eq!(normal_report(&native.join("play-v2"), &disc)["sp"], 42);
    let built = common::alchemii()
        .arg("build")
        .arg(&disc)
        .args(["--play", "--target", "web", "--out"])
        .arg(&out)
        .arg("--storage")
        .arg(root.join("library"))
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );

    let run = Command::new("node")
        .arg(out.join("play-v2/node-check.mjs"))
        .arg(&disc)
        .arg(root.join("fused"))
        .args(["--cycles", "2000"])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("fused-report.json")).unwrap()).unwrap();
    assert!(report["translated"].as_u64().unwrap() > 0, "{report}");
    assert_eq!(report["sp"], 42, "{report}");
}

#[test]
fn deep_acyclic_calls_return_through_normal_native_and_wasm_dispatch() {
    const LEVELS: usize = 1024;
    let temp = Scratch::new();
    let root = temp.path();
    let mut code = Vec::new();
    load_word(&mut code, 5, 0x8008_0000);
    code.push(d(14, 3, 0, 0));
    let call = code.len();
    code.extend([branch(call, call + 3, true), d(14, 1, 3, 0), 0x4800_0000]);
    for _ in 0..LEVELS {
        let start = code.len();
        code.extend([
            0x7c08_02a6,     // mflr r0
            d(37, 0, 5, -4), // stwu r0,-4(r5)
            branch(start + 2, start + 8, true),
            d(32, 0, 5, 0),
            d(14, 5, 5, 4),
            mtspr(0, 8),
            d(14, 3, 3, 1),
            0x4e80_0020,
        ]);
    }
    code.push(0x4e80_0020);
    let disc = dispatch_fixture(root, &code);
    for web in [false, true] {
        let out = root.join(if web { "web" } else { "native" });
        let mut build = common::alchemii();
        build
            .arg("build")
            .arg(&disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(root.join("library"))
            .arg("--play");
        if web {
            build.args(["--target", "web"]);
        }
        let result = build.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let dir = out.join("play-v2");
        let (mut run, report) = if web {
            let mut node = Command::new("node");
            node.arg("--stack-size=384")
                .arg(dir.join("node-check.mjs"))
                .arg(&disc)
                .arg(root.join("node"))
                .args(["--cycles", "50000"]);
            (node, root.join("node-report.json"))
        } else {
            let mut game = Command::new(dir.join("alchemii-game"));
            let report = root.join("native.json");
            game.arg(&disc)
                .args(["--headless", "--stats", "--max-cycles", "50000", "--report"])
                .arg(&report);
            (game, report)
        };
        let result = run.current_dir(root).output().unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "{stderr}");
        if !web {
            let bailouts: u64 = stderr
                .lines()
                .find_map(|l| l.strip_prefix("play_unwind_Depth="))
                .unwrap()
                .parse()
                .unwrap();
            assert!(bailouts > 0, "fixture never reached the host depth bound");
        }
        let report: serde_json::Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        assert_eq!(report["sp"], LEVELS, "web={web} {report}");
    }
}

// The two invalidation cases change a real instruction-cache binding at a
// deterministic point during a service or return, while Machine::run drives
// all dispatch and executes the generated checks and continuations.
#[test]
fn service_return_event_and_abort_boundaries_in_normal_dispatch() {
    let temp = Scratch::new();
    let root = temp.path();
    let mut code = vec![0; 12]; // call table for discovery
    let caller = code.len();
    code.extend([
        branch(caller, caller + 8, true),
        d(14, 3, 0, 7),
        0x4800_0000,
    ]);
    code.resize(caller + 8, 0);
    let leaf = code.len();
    code.extend([d(14, 8, 8, 1), 0x4e80_0020]);
    let loop_start = code.len().next_multiple_of(8);
    code.resize(loop_start, 0);
    // Changing r9 makes this a real loop, with a taken two-instruction back edge.
    code.extend([d(14, 9, 9, 1), 0x4200_fffc, 0x4800_0000]);
    let trap = code.len();
    code.extend([d(14, 6, 6, 1); 11]);
    code.extend([d(3, 4, 4, 0), d(14, 6, 6, 1), 0x4800_0000]); // twi eq,r4,0
    let tree = code.len();
    for level in 0..17 {
        let from = code.len();
        let save = 8 + level;
        code.extend([
            0x7c08_02a6 | (save << 21),
            branch(from + 1, from + 5, true),
            branch(from + 2, from + 5, true),
            mtspr(save, 8),
            0x4e80_0020,
        ]);
    }
    code.extend([d(14, 3, 3, 1), 0x4e80_0020]);
    let switch = code.len();
    let table_address = 0x8010_0000;
    load_word(&mut code, 3, table_address);
    code.extend([x(5, 3, 4, 23, false), mtspr(5, 9), 0x4e80_0420]); // lwzx, mtctr, bctr
    let mut table = Vec::new();
    for value in [41, 42, 43] {
        table.extend_from_slice(&(common::ENTRY + 4 * code.len() as u32).to_be_bytes());
        code.extend([d(14, 6, 0, value), 0x4e80_0020]);
    }
    let root_call = code.len();
    code.extend([branch(root_call, root_call + 2, true), 0x4800_0000]);
    let indirect = code.len();
    code.extend([0x7e88_02a6, 0x4e80_0421, d(14, 8, 8, 3)]); // mflr r20, bctrl, addi
    let shared = code.len();
    code.extend([mtspr(20, 8), 0x4e80_0020]);
    let clear_msr = code.len();
    code.extend([
        0x7c80_00a6,
        0x5484_045e,
        0x5484_07fa,
        0x7c80_0124,
        0x7ca0_00a6,
        0x4e80_0020,
    ]);
    let enable_msr = code.len();
    code.push(0x7c80_0124); // mtmsr r4, followed by eleven instructions to the deadline
    code.extend([d(14, 7, 7, 1); 10]);
    code.push(0x4e80_0020);
    let float_resume = code.len();
    code.extend([
        d(48, 1, 4, 0),
        d(48, 2, 4, 0),
        ps(4, 3, 1, 2, 0, 20), // ps_sub
        d(54, 1, 4, 8),        // the region must preserve raw f1
        0x4800_0000,
    ]);
    for (slot, target) in [
        caller, leaf, loop_start, trap, tree, switch, root_call, indirect, shared, clear_msr,
        enable_msr,
    ]
    .into_iter()
    .enumerate()
    {
        code[slot] = branch(slot, target, true);
    }
    code[11] = branch(11, float_resume, false);
    let disc = root.join("dispatch.iso");
    fs::write(
        &disc,
        fixture_with_data_address(root, &code, &table, table_address).iso,
    )
    .unwrap();
    let out = root.join("out");
    let build = common::alchemii()
        .arg("build")
        .arg(&disc)
        .arg("--out")
        .arg(&out)
        .arg("--storage")
        .arg(root.join("library"))
        .args(["--play", "--target", "alchemii-unknown-unknown"])
        .args(["--compiler", "llvm"])
        .output()
        .unwrap();
    let dir = out.join("play-v2/generated");
    assert!(
        dir.join("Cargo.toml").exists(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let shard = dir.join("llvm/shard000.ll");
    let original = fs::read_to_string(&shard).unwrap();
    assert!(
        original.contains("pswitch_miss"),
        "fixture lacks a guarded CTR transfer"
    );
    let mut ir =
        String::from("declare void @probe_return(ptr, i32)\ndeclare void @probe_enter(i32, i32)\n");
    let mut direct = false;
    let mut tail = false;
    for line in original.lines() {
        if line.starts_with("define ") {
            direct = line.starts_with("define i32 @alchemii_play_f");
        }
        if direct && !tail && line.trim_start().starts_with("ret i32 %") {
            ir.push_str("  call void @probe_return(ptr %m, i32 %base_pc)\n");
        }
        tail = line.contains("musttail call");
        ir.push_str(
            &line
                .replace("@pprt_play_service(", "@probe_service(")
                .replace("@pprt_play_block_service(", "@probe_block_service(")
                .replace("@pprt_play_abort(", "@probe_abort("),
        );
        ir.push('\n');
        if direct && line == "start:" {
            ir.push_str("  call void @probe_enter(i32 %base_pc, i32 %host_depth)\n");
        }
    }
    fs::write(shard, ir).unwrap();
    let bin = dir.join("src/bin");
    fs::create_dir_all(&bin).unwrap();
    let pcs = [
        caller,
        leaf,
        loop_start,
        trap,
        tree,
        switch,
        root_call,
        indirect,
        shared,
        clear_msr,
        enable_msr,
        float_resume,
    ]
    .map(|slot| common::ENTRY + slot as u32 * 4);
    fs::write(
        bin.join("probe.rs"),
        format!(
            "const PCS: [u32; 12] = {pcs:?};\n{}",
            include_str!("common/play_boundaries.rs.txt")
        ),
    )
    .unwrap();
    let mut probe = Command::new("cargo");
    probe.current_dir(dir).args([
        "test",
        "--release",
        "--offline",
        "--quiet",
        "--bin",
        "probe",
        "--",
        "--nocapture",
    ]);
    let result = probe.output().unwrap();
    assert!(
        result.status.success(),
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

/// A conditional branch from `from` to `to` (word indices).
fn bc_to(bo: u32, bi: u32, from: usize, to: usize) -> u32 {
    (16 << 26) | (bo << 21) | (bi << 16) | (((to as i32 - from as i32) * 4) as u32 & 0xfffc)
}

/// Build `code` for Play v2, check that its IR asks the runtime about `hooks` loops, each
/// after testing its count, and run it with and without `--play`. Both runs must
/// park at the last word with the same registers, cycles and exceptions. Returns the report's
/// loop rows from the run with the class.
fn play_mem_loops(
    code: &[u32],
    hooks: usize,
    name: &str,
) -> serde_json::Map<String, serde_json::Value> {
    let temp = Scratch::new();
    let root = temp.path();
    let disc = root.join(format!("{name}.iso"));
    fs::write(&disc, common::fixture(root, code, &[]).iso).unwrap();
    let out = root.join("out");
    let built = common::alchemii()
        .arg("build")
        .arg(&disc)
        .arg("--out")
        .arg(&out)
        .arg("--storage")
        .arg(root.join("library"))
        .arg("--play")
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let dir = out.join("play-v2");
    let ir = common::module_text(&dir, "shard000");
    assert_eq!(
        ir.matches("call i32 @pprt_play_copy_loop(").count(),
        hooks,
        "one hook per recognised loop"
    );
    assert_eq!(
        ir.lines()
            .filter(|line| line.starts_with("pcl_call") && line.ends_with(':'))
            .count(),
        hooks,
        "each loop tests its count before asking"
    );
    let run = |fast: Option<&str>| -> serde_json::Value {
        let report = dir.join("report.json");
        let mut command = Command::new(dir.join("alchemii-game"));
        command
            .current_dir(&dir)
            .arg(&disc)
            .args(["--headless", "--max-cycles", "1000000", "--report"])
            .arg(&report);
        if let Some(fast) = fast {
            command.arg(fast);
        }
        let run = command.output().unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        serde_json::from_slice(&fs::read(report).unwrap()).unwrap()
    };
    let plain = run(None);
    let fast = run(Some("--play"));
    let park = u64::from(common::ENTRY) + 4 * (code.len() as u64 - 1);
    assert_eq!(plain["pc"].as_u64(), Some(park), "the guest finished");
    for field in ["pc", "lr", "sp", "msr", "cycles", "exception_counts"] {
        assert_eq!(fast[field], plain[field], "{field}");
    }
    fast["library_shortcuts"]["loop_entries"]
        .as_object()
        .expect("loop rows")
        .clone()
}

/// Spec 05b §2.1: counted byte-copy loops in a Play v2 build try the host copy at their
/// back-edge, and `--play` runs them to the same registers, RAM and time as plain
/// guest code, while the report counts the calls the host copied.
#[test]
fn play_v2_byte_copy_loops_take_the_host_copy_and_match_guest_execution() {
    const SOURCE: u32 = 0x8010_0000;
    const DESTINATION: u32 = 0x8020_0000;
    let mut code = Vec::new();
    load_word(&mut code, 10, SOURCE);
    load_word(&mut code, 11, DESTINATION);
    // Fill 4 KiB of source with a pattern a word at a time.
    load_word(&mut code, 14, 0x1234_5679);
    load_word(&mut code, 15, 0x0103_0507);
    code.extend([d(14, 12, 0, 1024), mtspr(12, 9), d(14, 13, 10, -4)]);
    let fill = code.len();
    code.extend([d(37, 14, 13, 4), x(14, 14, 15, 266, false)]);
    code.push(bc_to(16, 0, code.len(), fill));
    // Twelve copies counted by CTR, of 901 to 912 bytes, from and to moving offsets.
    code.push(d(14, 20, 0, 12));
    let outer = code.len();
    code.extend([
        x(4, 10, 20, 266, false), // add r4, r10, r20
        d(14, 4, 4, -1),          // addi r4, r4, -1
        d(7, 3, 20, 3),           // mulli r3, r20, 3
        x(3, 3, 11, 266, false),  // add r3, r3, r11
        d(14, 3, 3, -1),          // addi r3, r3, -1
        d(14, 12, 20, 900),       // addi r12, r20, 900
        mtspr(12, 9),             // mtctr r12
    ]);
    let copy = code.len();
    code.extend([d(35, 0, 4, 1), d(39, 0, 3, 1)]); // lbzu r0, 1(r4); stbu r0, 1(r3)
    code.push(bc_to(16, 0, code.len(), copy)); // bdnz
    code.push(d(13, 20, 20, -1)); // addic. r20, r20, -1
    code.push(bc_to(4, 2, code.len(), outer)); // bne
    // Sixteen copies of a rotated loop entered at its recording decrement.
    code.push(d(14, 21, 0, 16));
    let outer = code.len();
    code.extend([
        x(4, 10, 21, 266, false), // add r4, r10, r21
        d(14, 4, 4, 99),          // addi r4, r4, 99
        d(14, 6, 11, 0x1fff),     // addi r6, r11, 0x1fff
        d(14, 5, 21, 1500),       // addi r5, r21, 1500
    ]);
    let enter = code.len();
    code.push(0); // patched: b test
    let body = code.len();
    code.extend([d(35, 0, 4, 1), d(39, 0, 6, 1)]); // lbzu r0, 1(r4); stbu r0, 1(r6)
    let test = code.len();
    code.push(d(13, 5, 5, -1)); // addic. r5, r5, -1
    code.push(bc_to(4, 2, code.len(), body)); // bne
    code[enter] = branch(enter, test, false);
    code.push(d(13, 21, 21, -1)); // addic. r21, r21, -1
    code.push(bc_to(4, 2, code.len(), outer)); // bne
    // Ten 8-byte copies counted by CTR: below break-even, so translated code never asks.
    code.push(d(14, 22, 0, 10));
    let outer = code.len();
    code.extend([
        x(4, 10, 22, 266, false), // add r4, r10, r22
        d(14, 4, 4, -1),          // addi r4, r4, -1
        d(14, 3, 11, 0x26ff),     // addi r3, r11, 0x26ff
        d(14, 12, 0, 8),          // li r12, 8
        mtspr(12, 9),             // mtctr r12
    ]);
    let small = code.len();
    code.extend([d(35, 0, 4, 1), d(39, 0, 3, 1)]); // lbzu r0, 1(r4); stbu r0, 1(r3)
    code.push(bc_to(16, 0, code.len(), small)); // bdnz
    code.push(d(13, 22, 22, -1)); // addic. r22, r22, -1
    code.push(bc_to(4, 2, code.len(), outer)); // bne
    // Fold the destination, the registers the loops left and the time base into LR.
    code.extend([
        d(14, 12, 0, 2560),
        mtspr(12, 9),
        d(14, 13, 11, -4),
        d(14, 7, 0, 0),
    ]);
    let sum = code.len();
    code.extend([
        d(33, 8, 13, 4),                                            // lwzu r8, 4(r13)
        x(7, 7, 8, 266, false),                                     // add r7, r7, r8
        (21 << 26) | (7 << 21) | (7 << 16) | (1 << 11) | (31 << 1), // rotlwi r7, r7, 1
    ]);
    code.push(bc_to(16, 0, code.len(), sum));
    for register in [0, 3, 4, 5, 6] {
        code.push(x(register, 7, 7, 316, false)); // xor r7, rN, r7
        code.push((21 << 26) | (7 << 21) | (7 << 16) | (3 << 11) | (31 << 1));
    }
    code.extend([
        x(8, 0, 0, 19, false), // mfcr r8
        x(7, 7, 8, 266, false),
        x(8, 1, 0, 339, false), // mfxer r8
        x(7, 7, 8, 266, false),
        x(8, 12, 8, 371, false), // mftb r8
        x(7, 7, 8, 266, false),
        mtspr(7, 8), // mtlr r7
        0x4800_0000, // park
    ]);

    let rows = play_mem_loops(&code, 3, "copies");
    // The 8-byte loop never reached the runtime.
    assert_eq!(rows.len(), 2, "{rows:?}");
    let head = |index: usize| (common::ENTRY + 4 * index as u32).to_string();
    for (index, entries) in [(copy, 12), (body, 16)] {
        let row = &rows[&head(index)];
        let calls = |kind: &str| row[kind]["calls"].as_u64().unwrap();
        assert_eq!(row["class"], "byte_copy_loop");
        assert_eq!(row["family"], "play-mem");
        assert_eq!(row["shadow_mismatches"], 0, "{row}");
        // Every entry asks at least once (more when a copy stops at a service point), and
        // every call copies, as a shadow while a domain qualifies (whole loops and loops
        // stopped at a service point are two domains) and natively after.
        assert!(row["calls"].as_u64().unwrap() >= entries, "{row}");
        assert_eq!(calls("other_guest"), 0, "{row}");
        assert_eq!(
            calls("native") + calls("initial_shadow") + calls("periodic_shadow"),
            row["calls"].as_u64().unwrap(),
            "{row}"
        );
        assert!(calls("initial_shadow") <= 6, "{row}");
        assert!(calls("native") >= entries - 6, "{row}");
    }
}

/// Spec 05b §2.2: counted fill loops in a Play v2 build try the host fill at their back-edge,
/// and `--play` runs them to the same registers, RAM and time as plain guest code,
/// while the report counts the calls the host filled.
#[test]
fn play_v2_fill_loops_take_the_host_fill_and_match_guest_execution() {
    const DESTINATION: u32 = 0x8020_0000;
    let mut code = Vec::new();
    load_word(&mut code, 11, DESTINATION);
    load_word(&mut code, 7, 0x1234_5678);
    // Twelve fills of 32-byte blocks of words counted by a recording decrement, of 41 to 52
    // blocks, each of another word.
    code.push(d(14, 20, 0, 12));
    let outer = code.len();
    code.extend([
        d(7, 3, 20, 36),         // mulli r3, r20, 36
        x(3, 3, 11, 266, false), // add r3, r3, r11
        d(14, 3, 3, -4),         // addi r3, r3, -4
        d(14, 0, 20, 40),        // addi r0, r20, 40
        x(7, 7, 20, 266, false), // add r7, r7, r20
    ]);
    let block = code.len();
    code.push(d(36, 7, 3, 4)); // stw r7, 4(r3)
    code.push(d(13, 0, 0, -1)); // addic. r0, r0, -1
    for offset in [8, 12, 16, 20, 24, 28] {
        code.push(d(36, 7, 3, offset)); // stw r7, offset(r3)
    }
    code.push(d(37, 7, 3, 32)); // stwu r7, 32(r3)
    code.push(bc_to(4, 2, code.len(), block)); // bne
    code.push(d(13, 20, 20, -1)); // addic. r20, r20, -1
    code.push(bc_to(4, 2, code.len(), outer)); // bne
    // Sixteen fills from odd addresses mixing byte, halfword and word stores, counted by CTR.
    code.push(d(14, 21, 0, 16));
    let outer = code.len();
    code.extend([
        x(3, 11, 21, 266, false), // add r3, r11, r21
        d(14, 3, 3, 0x2001),      // addi r3, r3, 0x2001
        d(14, 12, 21, 60),        // addi r12, r21, 60
        mtspr(12, 9),             // mtctr r12
    ]);
    let mixed = code.len();
    code.extend([
        d(38, 7, 3, 0), // stb r7, 0(r3)
        d(44, 7, 3, 1), // sth r7, 1(r3)
        d(38, 7, 3, 3), // stb r7, 3(r3)
        d(36, 7, 3, 4), // stw r7, 4(r3)
        d(14, 3, 3, 8), // addi r3, r3, 8
    ]);
    code.push(bc_to(16, 0, code.len(), mixed)); // bdnz
    code.push(d(13, 21, 21, -1)); // addic. r21, r21, -1
    code.push(bc_to(4, 2, code.len(), outer)); // bne
    // Ten fills of eight words: below break-even, so translated code never asks.
    code.push(d(14, 22, 0, 10));
    let outer = code.len();
    code.extend([
        d(14, 3, 11, 0x2ffc), // addi r3, r11, 0x2ffc
        d(14, 12, 0, 8),      // li r12, 8
        mtspr(12, 9),         // mtctr r12
    ]);
    let small = code.len();
    code.push(d(37, 7, 3, 4)); // stwu r7, 4(r3)
    code.push(bc_to(16, 0, code.len(), small)); // bdnz
    code.push(d(13, 22, 22, -1)); // addic. r22, r22, -1
    code.push(bc_to(4, 2, code.len(), outer)); // bne
    // Fold the destination, the registers the loops left and the time base into LR.
    code.extend([
        d(14, 12, 0, 3136),
        mtspr(12, 9),
        d(14, 13, 11, -4),
        d(14, 9, 0, 0),
    ]);
    let sum = code.len();
    code.extend([
        d(33, 8, 13, 4),                                            // lwzu r8, 4(r13)
        x(9, 9, 8, 266, false),                                     // add r9, r9, r8
        (21 << 26) | (9 << 21) | (9 << 16) | (1 << 11) | (31 << 1), // rotlwi r9, r9, 1
    ]);
    code.push(bc_to(16, 0, code.len(), sum));
    for register in [0, 3, 7, 20, 21, 22] {
        code.push(x(register, 9, 9, 316, false)); // xor r9, rN, r9
        code.push((21 << 26) | (9 << 21) | (9 << 16) | (3 << 11) | (31 << 1));
    }
    code.extend([
        x(8, 0, 0, 19, false), // mfcr r8
        x(9, 9, 8, 266, false),
        x(8, 1, 0, 339, false), // mfxer r8
        x(9, 9, 8, 266, false),
        x(8, 12, 8, 371, false), // mftb r8
        x(9, 9, 8, 266, false),
        mtspr(9, 8), // mtlr r9
        0x4800_0000, // park
    ]);

    let rows = play_mem_loops(&code, 3, "fills");
    // The eight-word loop never reached the runtime.
    assert_eq!(rows.len(), 2, "{rows:?}");
    let head = |index: usize| (common::ENTRY + 4 * index as u32).to_string();
    for (index, entries) in [(block, 12), (mixed, 16)] {
        let row = &rows[&head(index)];
        let calls = |kind: &str| row[kind]["calls"].as_u64().unwrap();
        assert_eq!(row["class"], "fill_loop");
        assert_eq!(row["family"], "play-mem");
        assert_eq!(row["shadow_mismatches"], 0, "{row}");
        assert!(row["calls"].as_u64().unwrap() >= entries, "{row}");
        assert_eq!(calls("other_guest"), 0, "{row}");
        assert_eq!(
            calls("native") + calls("initial_shadow") + calls("periodic_shadow"),
            row["calls"].as_u64().unwrap(),
            "{row}"
        );
        assert!(calls("initial_shadow") <= 6, "{row}");
        assert!(calls("native") >= entries - 6, "{row}");
    }
}
