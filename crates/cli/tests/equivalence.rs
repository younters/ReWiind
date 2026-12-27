#![cfg_attr(test, allow(clippy::unwrap_used))]

#[allow(dead_code)]
mod common;

#[allow(dead_code)]
#[path = "common/exception_programs.rs"]
mod exception_programs;

use common::{DOL_OFFSET, ENTRY, Scratch, d, fixture, mtspr, put, x};
use std::{fs, process::Command};

fn memory_forms() -> Vec<u32> {
    let mut code = vec![d(14, 26, 0, 4)]; // Indexed accesses use an aligned offset.
    for opcode in 32..=55 {
        code.push(d(14, 25, 28, 0)); // Each update form starts at the same scratch address.
        let reg = if matches!(opcode, 46 | 47) { 30 } else { 3 };
        code.push(d(opcode, reg, 25, 8));
    }
    for xo in [
        23, 55, 87, 119, 151, 183, 215, 247, 279, 311, 343, 375, 407, 439, 534, 535, 567, 599, 631,
        662, 663, 695, 727, 759, 790, 918, 983,
    ] {
        code.push(d(14, 25, 28, 0));
        code.push(x(3, 25, 26, xo, false));
    }
    code.extend([
        x(4, 28, 4, 597, false), // lswi
        x(4, 28, 4, 725, false), // stswi
        mtspr(26, 1),            // XER byte count for the indexed string forms
        x(4, 28, 26, 533, false),
        x(4, 28, 26, 661, false),
        x(3, 28, 26, 20, false), // lwarx
        x(3, 28, 26, 150, true), // stwcx.
        d(56, 2, 28, 8),         // psq_l
        d(60, 2, 28, 8),         // psq_st
        d(14, 25, 28, 0),
        d(57, 2, 25, 8), // psq_lu
        d(61, 2, 25, 8), // psq_stu
    ]);
    for xo in [6, 7, 38, 39] {
        code.push(d(14, 25, 28, 0));
        code.push(4 << 26 | 2 << 21 | 25 << 16 | 26 << 11 | xo << 1);
    }
    code
}

fn arithmetic_and_flags() -> Vec<u32> {
    let mut code: Vec<_> = [7, 8, 12, 13, 14, 15, 24, 25, 26, 27, 28, 29]
        .into_iter()
        .map(|opcode| d(opcode, 4, 5, 0x96ab))
        .collect();
    for (xo, rhs) in [
        (8, 6),
        (10, 6),
        (11, 6),
        (24, 6),
        (26, 0),
        (28, 6),
        (40, 6),
        (60, 6),
        (75, 6),
        (104, 0),
        (124, 6),
        (136, 6),
        (138, 6),
        (200, 0),
        (202, 0),
        (232, 0),
        (234, 0),
        (235, 6),
        (266, 6),
        (284, 6),
        (316, 6),
        (412, 6),
        (444, 6),
        (459, 6),
        (476, 6),
        (491, 6),
        (536, 6),
        (792, 6),
        (824, 6),
        (922, 0),
        (954, 0),
    ] {
        code.push(x(4, 5, rhs, xo, true));
        code.push(x(7, 0, 0, 19, false)); // Observe each record-form result in mfcr.
        if matches!(
            xo,
            8 | 10 | 40 | 104 | 136 | 138 | 200 | 202 | 232 | 234 | 235 | 266 | 459 | 491
        ) {
            code.push(x(4, 5, rhs, xo | 0x200, true));
            code.push(x(7, 0, 0, 19, false));
        }
    }
    for xo in [33, 129, 193, 225, 257, 289, 417, 449] {
        code.push(19 << 26 | 7 << 21 | 1 << 16 | 2 << 11 | xo << 1);
    }
    for opcode in [20, 21, 23] {
        code.push(d(opcode, 4, 5, (6 << 11) | (27 << 6) | (4 << 1) | 1));
    }
    code.extend([
        x(4, 5, 6, 0, false),                       // cmp cr1
        x(0, 5, 6, 32, false),                      // cmpl cr0
        d(10, 0, 5, 0x7342),                        // cmpli replaces CR0
        19 << 26 | 4 << 21,                         // mcrf cr1,cr0
        31 << 26 | 7 << 21 | 0x81 << 12 | 144 << 1, // mtcrf
        x(0, 0, 0, 512, false),                     // mcrxr
        x(0, 0, 0, 598, false),                     // sync
    ]);
    for spr in [1, 8, 9] {
        code.push(mtspr(6, spr));
        code.push(x(7, spr, 0, 339, false));
    }
    code
}

fn floating_forms() -> Vec<u32> {
    let form = |opcode: u32, a: u32, b: u32, c: u32, xo: u32, record: u32| {
        opcode << 26 | 7 << 21 | a << 16 | b << 11 | c << 6 | xo << 1 | record
    };
    let mut code = Vec::new();
    for opcode in [4, 59, 63] {
        for xo in [18, 20, 21] {
            code.push(form(opcode, 2, 3, 0, xo, 1));
        }
        code.push(form(opcode, 2, 0, 4, 25, 1)); // Multiply uses FRC.
        for xo in 28..=31 {
            code.push(form(opcode, 2, 3, 4, xo, 1));
        }
    }
    for opcode in [4, 63] {
        for xo in [26, 40, 72, 136, 264] {
            code.push(form(opcode, 0, 3, 0, xo, 1));
        }
        code.push(form(opcode, 2, 3, 4, 23, 1)); // fsel / ps_sel
    }
    code.extend([
        form(59, 0, 3, 0, 24, 1), // fres
        form(63, 0, 3, 0, 12, 1), // frsp
        form(4, 0, 3, 0, 24, 1),  // ps_res
    ]);
    for xo in [10, 11, 14, 15] {
        code.push(form(4, 2, 3, 4, xo, 1)); // ps_sum and ps_madds
    }
    for xo in [12, 13] {
        code.push(form(4, 2, 0, 4, xo, 1)); // ps_muls
    }
    for (opcode, xo) in [(63, 0), (63, 32), (4, 0), (4, 32), (4, 64), (4, 96)] {
        code.push(opcode << 26 | 4 << 21 | 2 << 16 | 3 << 11 | xo << 1);
    }
    for xo in [528, 560, 592, 624] {
        code.push(form(4, 2, 3, 0, xo, 1)); // ps_merge
    }
    code.extend([
        form(63, 0, 3, 0, 14, 1),                 // fctiw
        form(63, 0, 3, 0, 15, 1),                 // fctiwz
        form(63, 0, 0, 0, 583, 1),                // mffs
        63 << 26 | 4 << 21 | 4 << 16 | 64 << 1,   // mcrfs
        63 << 26 | 31 << 21 | 38 << 1,            // mtfsb1 sets the low rounding bit.
        63 << 26 | 31 << 21 | 70 << 1,            // mtfsb0 clears it.
        63 << 26 | 28 << 21 | 2 << 11 | 134 << 1, // mtfsfi sets rounding to truncate.
        63 << 26 | 0xff << 17 | 711 << 1,         // mtfsf restores FPSCR from zero in f0.
    ]);
    code
}

fn seeded_program() -> Vec<u32> {
    let mut seed = 0x902d_a541u32;
    let mut code = Vec::new();
    for n in 0..400 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let dst = (seed >> 24) % 25 + 1;
        let a = (seed >> 16) % 25 + 1;
        let b = (seed >> 8) % 25 + 1;
        let imm = seed as i16 as i32;
        let mem = (seed & 0xfc) as i32;
        let float = |xo: u32| 63 << 26 | dst << 21 | a << 16 | b << 11 | xo << 1;
        code.push(match seed >> 29 {
            0 => d(14, dst, a, imm),
            1 => x(dst, a, b, 266, false),
            2 => d(32, dst, 28, mem),
            3 => d(36, dst, 28, mem),
            4 => float(21),              // fadd
            5 => float(20),              // fsub
            6 => x(dst, a, b, 10, true), // addc.
            _ => d(26, a, dst, imm),
        });
        if n % 9 == 0 {
            code.extend([d(11, 0, dst, 0), 0x4180_0008, d(14, dst, dst, 1)]); // blt skips addi
        }
    }
    for word in [arithmetic_and_flags(), floating_forms(), memory_forms()].concat() {
        assert!(
            !matches!(
                alchemii_ppc::lower(word),
                alchemii_ppc::Op::Illegal | alchemii_ppc::Op::Unsupported(_)
            ),
            "invalid directed fixture word {word:08x}"
        );
        code.push(word);
    }
    code.extend([
        d(14, 27, 0, 8),
        mtspr(27, 9),
        d(14, 24, 24, 3),
        0x4200_fffc, // bdnz
        d(38, 23, 29, 0),
        d(44, 21, 29, 2),
        d(36, 20, 29, 4),
        d(54, 7, 29, 8),
        d(32, 11, 29, 0),
        0x4400_0002,
        d(36, 11, 29, 0x20),
    ]);
    code
}

#[test]
fn reference_fallback_and_generated_code_agree() {
    let root = Scratch::new();
    let generated = root.path().join("out/generated");
    let mut code = seeded_program();
    code.push(0); // Illegal encoding terminates discovery beyond the halt store.
    assert!(code.len() * 4 <= exception_programs::QUANTIZED_BASE);
    code.resize(exception_programs::QUANTIZED_BASE / 4, 0);
    let mut pointers = Vec::new();
    for program in exception_programs::quantized_programs() {
        code.resize(exception_programs::align_case(code.len()), 0);
        let entry = ENTRY + (code.len() as u32 * 4);
        pointers.extend_from_slice(&entry.to_be_bytes());
        code.extend(program);
    }
    assert!(code.len() * 4 <= exception_programs::CASE_BASE);
    code.resize(exception_programs::CASE_BASE / 4, 0);
    let mut text_split = None;
    for (index, program) in exception_programs::programs().into_iter().enumerate() {
        code.resize(exception_programs::align_case(code.len()), 0);
        let entry = ENTRY + (code.len() as u32 * 4);
        pointers.extend_from_slice(&entry.to_be_bytes());
        if index == exception_programs::INDIRECT_CASE {
            pointers
                .extend_from_slice(&(entry + exception_programs::FUNCTION_OFFSET).to_be_bytes());
        }
        if index == exception_programs::INTERRUPT_CONTEXT_CASE {
            pointers.extend_from_slice(
                &(entry + exception_programs::INTERRUPT_HANDLER_OFFSET).to_be_bytes(),
            );
        }
        if index == exception_programs::UNDISCOVERED_LINE_CASE {
            pointers.extend_from_slice(
                &(entry + exception_programs::UNDISCOVERED_ENTRY_SLOT * 4).to_be_bytes(),
            );
        }
        if index == exception_programs::ICACHE_CROSS_CASE {
            text_split = Some((code.len() + exception_programs::ICACHE_TARGET_SLOT) as u32 * 4);
        }
        code.extend(program);
        // A valid separator that never runs: a case program reached only through a data
        // pointer must not fall into a word that rejects it as data (spec 05 section 3.1).
        code.push(0x4800_0000);
    }
    let mut iso = fixture(root.path(), &code, &pointers).iso;
    let text_split = text_split.unwrap();
    // Leave both callers in section 0 and put only the cross-section callee in section 1.
    put(&mut iso, DOL_OFFSET + 0x90, text_split);
    put(&mut iso, DOL_OFFSET + 0x04, 0x100 + text_split);
    put(&mut iso, DOL_OFFSET + 0x4c, ENTRY + text_split);
    put(
        &mut iso,
        DOL_OFFSET + 0x94,
        code.len() as u32 * 4 - text_split,
    );
    let disc = root.path().join("disc.iso");
    fs::write(&disc, iso).unwrap();
    // Stop after emission, then add a standalone verification shell to the test workspace.
    let output = Command::new(env!("CARGO_BIN_EXE_alchemii"))
        .arg("build")
        .arg(&disc)
        .arg("--out")
        .arg(root.path().join("out"))
        .args(["--target", "alchemii-unknown-unknown"])
        .arg("--storage")
        .arg(root.path().join("library"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        generated.join("Cargo.toml").is_file(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::create_dir(generated.join("src/bin")).unwrap();
    fs::write(
        generated.join("src/bin/probe.rs"),
        include_str!("common/equivalence.rs.txt"),
    )
    .unwrap();
    fs::create_dir(generated.join("src/bin/support")).unwrap();
    fs::write(
        generated.join("src/bin/support/exception_programs.rs"),
        include_bytes!("common/exception_programs.rs"),
    )
    .unwrap();
    let output = Command::new("cargo")
        .args(["run", "--release", "--offline", "--quiet", "--bin", "probe"])
        .current_dir(generated)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
