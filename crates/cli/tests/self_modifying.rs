#![cfg_attr(test, allow(clippy::unwrap_used))]

#[allow(dead_code)]
mod common;

use common::{DOL_OFFSET, ENTRY, Scratch, branch, d, fixture, load_word, put, x};
use std::{fs, process::Command};

#[test]
fn generated_block_exits_on_icbi_and_direct_call_rechecks_the_target() {
    let function_words = [
        d(11, 0, 12, 0),
        0x4182_000c, // beq to slot 4
        d(36, 11, 7, 16),
        x(0, 0, 7, 982, false), // icbi changes the line currently executing
        d(14, 3, 0, 9),
        0x4e80_0020,
        // Distinguish the return and its zero-filled tail from the fixture's REL.
        0xdead_beef,
        0xcafe_f00d,
    ];
    let root = Scratch::new();
    let mut code = Vec::new();
    load_word(&mut code, 7, 0); // Function address patched after layout.
    code.push(d(14, 12, 0, 0));
    let first = code.len();
    code.extend([0, d(14, 5, 3, 0)]);
    load_word(&mut code, 11, d(14, 3, 0, 13));
    code.extend([
        x(0, 0, 7, 1014, false), // dcbz clears the data backing the translated line.
        d(32, 10, 7, 16),
        x(5, 5, 10, 266, false), // Add zero if the RAM write took effect.
        x(0, 0, 7, 86, false),   // dcbf
        x(0, 0, 7, 54, false),   // dcbst
        x(0, 0, 7, 470, false),  // dcbi
    ]);
    let second = code.len();
    code.extend([0, x(5, 5, 3, 266, false)]);
    // Restore the function body and install the new instruction before its icbi.
    for (index, &word) in function_words.iter().enumerate() {
        if index == 4 {
            code.push(d(36, 11, 7, 16));
        } else {
            load_word(&mut code, 10, word);
            code.push(d(36, 10, 7, index as i32 * 4));
        }
    }
    code.push(d(14, 12, 0, 1));
    let third = code.len();
    code.extend([0, x(5, 5, 3, 266, false), d(14, 12, 0, 0)]);
    let fourth = code.len();
    code.extend([0, x(5, 5, 3, 266, false), d(14, 3, 5, 0), 0x4400_0002]);

    let function = code.len().next_multiple_of(8);
    code.resize(function, 0);
    code.extend(function_words);
    for call in [first, second, third, fourth] {
        code[call] = branch(call, function, true);
    }
    let target = ENTRY + function as u32 * 4;
    code[0] = d(15, 7, 0, (target >> 16) as i32);
    code[1] = d(24, 7, 7, (target & 0xffff) as i32);

    let mut bytes = fixture(root.path(), &code, &[]).iso;
    // Split the caller and target into separately bound DOL text sections.
    put(&mut bytes, DOL_OFFSET + 0x90, function as u32 * 4);
    put(&mut bytes, DOL_OFFSET + 0x04, 0x100 + function as u32 * 4);
    put(&mut bytes, DOL_OFFSET + 0x4c, target);
    put(&mut bytes, DOL_OFFSET + 0x94, 8 * 4);
    let disc = root.path().join("disc.iso");
    fs::write(&disc, bytes).unwrap();
    let out = root.path().join("out");
    let build = Command::new(env!("CARGO_BIN_EXE_alchemii"))
        .arg("build")
        .arg(&disc)
        .arg("--out")
        .arg(&out)
        .arg("--storage")
        .arg(out.with_extension("library"))
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(out.join("alchemii-game"))
        .arg(&disc)
        .arg("--guest-result")
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8(run.stdout).unwrap();
    // 9 + 9 before invalidation, 13 from the rewritten instruction in the same
    // call as icbi and 13 on the later direct call from the caller's code region.
    assert!(stdout.contains("result=44"), "{stdout}");
    assert!(stdout.contains("fallback=6 "), "{stdout}");
}
