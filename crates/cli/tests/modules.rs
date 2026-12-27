#![cfg_attr(test, allow(clippy::unwrap_used))]

#[allow(dead_code)]
mod common;

use common::{DATA, DOL_OFFSET, ENTRY, Scratch, branch, d, fixture, load_word, mtspr, put, x};
use std::{fs, process::Command};

const A: &[u32] = &[
    0x4800_0000,
    0x3860_002a,
    0x4e80_0020,
    0x3860_001f,
    0x4e80_0020,
];
const B: &[u32] = &[0x4800_0000, 0x6000_0001];

fn rel(id: u32, code: &[u32], target: u32, addend: u32, unresolved: Option<u32>) -> Vec<u8> {
    let section = 0x60;
    let import = section + code.len() * 4;
    let relocations = import + 8;
    let mut file = vec![0; relocations + 24];
    put(&mut file, 0, id);
    put(&mut file, 0xc, 2);
    put(&mut file, 0x10, 0x4c);
    put(&mut file, 0x1c, 3);
    put(&mut file, 0x24, relocations as u32);
    put(&mut file, 0x28, import as u32);
    put(&mut file, 0x2c, 8);
    file[0x30] = 1;
    if let Some(unresolved) = unresolved {
        file[0x32] = 1;
        put(&mut file, 0x3c, unresolved);
    }
    put(&mut file, 0x54, section as u32 | 1);
    put(&mut file, 0x58, code.len() as u32 * 4);
    for (i, &word) in code.iter().enumerate() {
        put(&mut file, section + i * 4, word);
    }
    put(&mut file, import, target);
    put(&mut file, import + 4, relocations as u32);
    // SECTION 1, REL24 targeting section 1, END.
    file[relocations + 2..relocations + 4].copy_from_slice(&[202, 1]);
    file[relocations + 10..relocations + 12].copy_from_slice(&[10, 1]);
    put(&mut file, relocations + 12, addend);
    file[relocations + 18] = 203;
    file
}

fn copy_words(code: &mut Vec<u32>, destination: u32, source_offset: i32, words: usize) {
    for offset in (0..(words as i32 * 4)).step_by(4) {
        code.extend([
            d(32, 6, 10, source_offset + offset),
            d(36, 6, destination, offset),
        ]);
    }
}

fn patch_branch(code: &mut Vec<u32>, source: u32, target: u32, addend: i32) {
    code.extend([
        x(6, source, target, 40, false), // subf: target - source
        d(14, 6, 6, addend),
        21 << 26 | 6 << 21 | 6 << 16 | 6 << 6 | 29 << 1, // rlwinm 6,6,0,6,29
        d(25, 6, 6, 0x4800),                             // oris: branch opcode
        d(36, 6, source, 0),
        x(0, 0, source, 982, false), // icbi 0,source
    ]);
}

fn call(code: &mut Vec<u32>, reg: u32) {
    code.extend([mtspr(reg, 9), 0x4e80_0421, x(5, 5, 3, 266, false)]); // bctrl; accumulate result
}

/// Puts these modules in place of the files of the disc.
fn add_modules(image: &mut Vec<u8>, modules: [Vec<u8>; 2]) {
    let fst = u32::from_be_bytes(image[0x424..0x428].try_into().unwrap()) as usize;
    let second_name = fst + 48 + 14;
    image[second_name..second_name + 10].copy_from_slice(b"target.rel");
    for (entry, bytes) in [24, 36].into_iter().zip(modules) {
        let start = image.len().next_multiple_of(32);
        image.resize(start, 0);
        put(image, fst + entry + 4, start as u32);
        put(image, fst + entry + 8, bytes.len() as u32);
        image.extend(bytes);
    }
}

fn build_and_run(root: &Scratch, image: Vec<u8>) -> String {
    let disc = root.path().join("disc.iso");
    fs::write(&disc, image).unwrap();
    let out = root.path().join("out");
    let built = Command::new(env!("CARGO_BIN_EXE_alchemii"))
        .arg("build")
        .arg(&disc)
        .arg("--out")
        .arg(&out)
        .arg("--storage")
        .arg(out.with_extension("library"))
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let result = Command::new(out.join("alchemii-game"))
        .arg(disc)
        .arg("--guest-result")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn guest_rel_loader_uses_native_translations_for_each_binding() {
    let root = Scratch::new();
    let mut code = Vec::new();
    load_word(&mut code, 10, DATA);
    code.push(d(14, 5, 0, 0));
    for (a, b) in [(0x8000_8000, 0x8000_9000), (0x8000_a000, 0x8000_b000)] {
        load_word(&mut code, 7, a);
        load_word(&mut code, 8, b);
        copy_words(&mut code, 7, 0, A.len());
        copy_words(&mut code, 8, (A.len() * 4) as i32, B.len());
        patch_branch(&mut code, 7, 8, 0);
        patch_branch(&mut code, 8, 7, 4);
        call(&mut code, 7);
    }
    // Patch the second instance to its local unresolved handler.
    patch_branch(&mut code, 7, 7, 12);
    call(&mut code, 7);
    // Replace A2 with B at the same physical address. It now links back to A1.
    copy_words(&mut code, 7, (A.len() * 4) as i32, B.len());
    load_word(&mut code, 8, 0x8000_8000);
    patch_branch(&mut code, 7, 8, 4);
    call(&mut code, 7);
    code.extend([d(14, 3, 5, 0), 0x4400_0002]);

    let data: Vec<u8> = A
        .iter()
        .chain(B)
        .flat_map(|word| word.to_be_bytes())
        .collect();
    let mut image = fixture(root.path(), &code, &data).iso;
    add_modules(
        &mut image,
        [rel(7, A, 8, 0, Some(12)), rel(8, B, 7, 4, None)],
    );
    let result = build_and_run(&root, image);
    // A1 -> B1 -> A1 success, A2 -> B2 -> A2 success, A2 unresolved, replacement B -> A1 success.
    assert!(result.contains("result=157"), "{result}");
    assert!(result.contains("fallback=0"), "{result}");
}

/// Relocations of `REFERS`: the offset, the kind and the index of the address it refers to.
const FIELDS: [(u32, u8, usize); 7] = [
    (6, 6, 0),   // ADDR16_HA
    (10, 4, 0),  // ADDR16_LO
    (14, 5, 1),  // ADDR16_HI
    (18, 4, 1),  // ADDR16_LO
    (32, 10, 2), // REL24
    (40, 11, 3), // REL14
    (48, 10, 4), // REL24
];

/// A module that refers to a word and a halfword of the executable, calls two functions of it
/// and ends in a third.
fn refers() -> Vec<u32> {
    vec![
        x(31, 8, 0, 339, false), // mflr r31
        d(15, 4, 0, 0),          // lis r4,0
        d(32, 6, 4, 0),          // lwz r6,0(r4)
        d(15, 4, 0, 0),          // lis r4,0
        d(24, 4, 4, 0),          // ori r4,r4,0
        d(40, 7, 4, 0),          // lhz r7,0(r4)
        x(5, 5, 6, 266, false),  // add r5,r5,r6
        x(5, 5, 7, 266, false),  // add r5,r5,r7
        0x4800_0001,             // bl
        d(11, 0, 5, 0),          // cmpwi r5,0
        0x4082_0001,             // bnel
        mtspr(31, 8),            // mtlr r31
        0x4800_0000,             // b
    ]
}

fn module_file(id: u32, code: &[u32], addresses: [u32; 5]) -> Vec<u8> {
    let section = 0x60;
    let import = section + code.len() * 4;
    let relocations = import + 8;
    let mut file = vec![0; relocations + 8 * (FIELDS.len() + 2)];
    for (at, word) in [
        (0, id),
        (0xc, 2),
        (0x10, 0x4c),
        (0x1c, 3),
        (0x24, relocations as u32),
        (0x28, import as u32),
        (0x2c, 8),
        (0x54, section as u32 | 1),
        (0x58, code.len() as u32 * 4),
        (import + 4, relocations as u32),
    ] {
        put(&mut file, at, word);
    }
    file[0x30] = 1;
    for (i, &word) in code.iter().enumerate() {
        put(&mut file, section + i * 4, word);
    }
    file[relocations + 2..relocations + 4].copy_from_slice(&[202, 1]);
    let mut last = 0;
    for (i, (offset, kind, to)) in FIELDS.into_iter().enumerate() {
        let at = relocations + 8 * (i + 1);
        put(&mut file, at, (offset - last) << 16 | u32::from(kind) << 8);
        put(&mut file, at + 4, addresses[to]);
        last = offset;
    }
    file[relocations + 8 * (FIELDS.len() + 1) + 2] = 203;
    file
}

fn linked(code: &[u32], addresses: [u32; 5], base: u32) -> Vec<u32> {
    let mut code = code.to_vec();
    for (offset, kind, to) in FIELDS {
        let field = alchemii_runtime::Relocation {
            offset,
            kind,
            target_module: 0,
            target_section: 0,
            addend: addresses[to],
        };
        code[offset as usize / 4] |= field.encode(addresses[to], base + offset);
    }
    code
}

/// Spec 05h step 1: Play code runs the relocated instructions that refer to the executable.
#[test]
fn play_runs_references_of_modules_to_the_executable() {
    const IMAGES: u32 = 0x8000_4000;
    const BASES: [u32; 2] = [0x8000_8000, 0x8000_a000];
    // A word whose low half counts as negative, and a halfword, for each module.
    const WORDS: [u32; 2] = [0x8003_9000, 0x8003_a000];
    const HALVES: [u32; 2] = [0x8003_7000, 0x8003_7010];
    const VALUES: [[u32; 2]; 2] = [[1000, 7], [20_000, 9]];
    let module = refers();
    let size = module.len() as u32 * 4;

    let mut code = vec![0]; // To the main routine.
    let copy = code.len(); // The module at r8 to r7, for the CPU to run. Uses r6 and r9.
    code.extend([
        d(14, 9, 0, module.len() as i32),
        mtspr(9, 9),
        d(32, 6, 8, 0),
        d(36, 6, 7, 0),
        x(0, 0, 7, 86, false),  // dcbf
        x(0, 0, 7, 982, false), // icbi
        d(14, 7, 7, 4),
        d(14, 8, 8, 4),
        0x4200_ffe8, // bdnz, six back
        0x4e80_0020,
    ]);
    let mut functions = [[0; 3]; 2];
    for (module, functions) in functions.iter_mut().enumerate() {
        functions[0] = code.len();
        code.extend([d(14, 5, 5, 3 + module as i32), 0x4e80_0020]);
        functions[1] = code.len();
        code.push(d(7, 5, 5, 3 + 2 * module as i32)); // mulli
        if module == 0 {
            // With r13 set, the other module takes the place of the caller.
            code.extend([
                d(11, 0, 13, 0),
                0x4d82_0020, // beqlr
                d(14, 13, 0, 0),
                x(30, 8, 0, 339, false),
            ]);
            load_word(&mut code, 7, BASES[0]);
            load_word(&mut code, 8, IMAGES + 2 * size);
            code.push(branch(code.len(), copy, true));
            code.push(mtspr(30, 8));
        }
        code.push(0x4e80_0020);
        functions[2] = code.len();
        code.extend([d(14, 5, 5, 1 + 99 * module as i32), 0x4e80_0020]);
    }
    code[0] = branch(0, code.len(), false);
    code.extend([d(14, 5, 0, 0), d(14, 13, 0, 0)]);
    for module in 0..2 {
        load_word(&mut code, 9, WORDS[module]);
        code.extend([d(14, 6, 0, VALUES[module][0] as i32), d(36, 6, 9, 0)]);
        load_word(&mut code, 9, HALVES[module]);
        code.extend([d(14, 6, 0, VALUES[module][1] as i32), d(44, 6, 9, 0)]);
    }
    let mut expected = 0u32;
    // Image 0 and 1 are the first module at both bases, 2 is the second at the first base.
    for (image, replaced) in [(0, false), (2, false), (1, false), (0, false), (0, true)] {
        let base = BASES[image as usize % 2];
        load_word(&mut code, 7, base);
        load_word(&mut code, 8, IMAGES + image * size);
        code.push(branch(code.len(), copy, true));
        code.push(d(14, 13, 0, i32::from(replaced)));
        load_word(&mut code, 9, base);
        code.extend([mtspr(9, 9), 0x4e80_0421]);
        let module = image / 2;
        let [word, half] = VALUES[module as usize];
        expected = (expected + word + half + 3 + module).wrapping_mul(3 + 2 * module);
        expected += if module == 1 || replaced { 100 } else { 1 };
    }
    code.extend([d(14, 1, 5, 0), 0x4800_0000]);

    let address = |index: usize| ENTRY + 4 * index as u32;
    let addresses = [0, 1].map(|module| {
        let [bump, scale, tail] = functions[module].map(address);
        [WORDS[module], HALVES[module], bump, scale, tail]
    });
    let data: Vec<u8> = [
        linked(&module, addresses[0], BASES[0]),
        linked(&module, addresses[0], BASES[1]),
        linked(&module, addresses[1], BASES[0]),
    ]
    .iter()
    .flatten()
    .flat_map(|word| word.to_be_bytes())
    .collect();
    let root = Scratch::new();
    let mut image = common::fixture_with_data_address(root.path(), &code, &data, IMAGES).iso;
    add_modules(
        &mut image,
        [0, 1].map(|n| module_file(7 + n as u32, &module, addresses[n])),
    );
    let disc = root.path().join("disc.iso");
    fs::write(&disc, image).unwrap();

    for (name, options) in [
        ("exact", &[][..]),
        ("play", &["--play"]),
        ("compact", &["--play", "--play-tiers", "compact"]),
        ("web", &["--play", "--target", "web"]),
    ] {
        let out = root.path().join(name);
        let built = Command::new(env!("CARGO_BIN_EXE_alchemii"))
            .arg("build")
            .arg(&disc)
            .args(options)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(root.path().join("library"))
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&built.stderr)
        );
        let runs = root.path().join(format!("{name}-run"));
        let report = root.path().join(format!("{name}-run-report.json"));
        let mut run = if name == "web" {
            let mut node = Command::new("node");
            node.arg(out.join("play-v2/node-check.mjs"))
                .arg(&disc)
                .arg(&runs)
                .args(["--cycles", "20000"]);
            node
        } else {
            let dir = if name == "exact" {
                &out
            } else {
                &out.join("play-v2")
            };
            let mut game = Command::new(dir.join("alchemii-game"));
            game.arg(&disc)
                .args(["--headless", "--max-cycles", "20000", "--report"])
                .arg(&report);
            game
        };
        let run = run.output().unwrap();
        assert!(
            run.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        assert_eq!(report["sp"], expected, "{name}: {report}");
        // Each of the six copies ends in an `icbi` per word, which counts here too.
        let copies = 6 * module.len();
        let relocated = if name == "exact" { 5 * FIELDS.len() } else { 0 };
        assert_eq!(
            report["fallback_by_reason"]["not_open_coded"],
            copies + relocated,
            "{name}: {report}"
        );
    }
}

// Spec 01 section 1: a second executable, linked at an address the main one uses.
#[test]
fn an_executable_loaded_over_the_main_one_runs_translated() {
    let root = Scratch::new();
    let first = [d(14, 3, 0, 1), 0x4e80_0020, 0, 0, 0, 0, 0, 0];
    let second = [
        x(0, 8, 0, 339, false), // mflr 0
        branch(1, 4, true),
        mtspr(0, 8),
        0x4e80_0020,
        d(14, 3, 0, 20),
        0x4e80_0020,
        0,
        0,
    ];
    let shared = ENTRY + 0x1000;
    let mut code = Vec::new();
    load_word(&mut code, 7, shared);
    code.push(d(14, 5, 0, 0));
    call(&mut code, 7);
    load_word(&mut code, 10, DATA);
    copy_words(&mut code, 7, 0, second.len());
    code.push(x(0, 0, 7, 982, false)); // icbi
    call(&mut code, 7);
    code.extend([d(14, 3, 5, 0), 0x4400_0002]);
    let loader = code.len().next_multiple_of(8);
    code.resize(loader, 0);
    code.extend(first);

    let words = second.iter().flat_map(|word: &u32| word.to_be_bytes());
    let mut image = fixture(root.path(), &code, &words.clone().collect::<Vec<_>>()).iso;
    let text = |dol: &mut [u8], slot: usize, offset: usize, address: u32, size: usize| {
        put(dol, slot * 4, offset as u32);
        put(dol, 0x48 + slot * 4, address);
        put(dol, 0x90 + slot * 4, size as u32);
    };
    let main = &mut image[DOL_OFFSET..];
    text(main, 0, 0x100, ENTRY, loader * 4);
    text(main, 1, 0x100 + loader * 4, shared, first.len() * 4);
    let mut other = vec![0; 0x100];
    text(&mut other, 0, 0x100, shared, second.len() * 4);
    put(&mut other, 0xe0, shared);
    other.extend(words);
    let fst = u32::from_be_bytes(image[0x424..0x428].try_into().unwrap()) as usize;
    let start = image.len().next_multiple_of(32);
    image.resize(start, 0);
    put(&mut image, fst + 40, start as u32);
    put(&mut image, fst + 44, other.len() as u32);
    image.extend(other);

    let result = build_and_run(&root, image);
    assert!(result.contains("result=21"), "{result}");
    assert!(result.contains("fallback=0"), "{result}");
}
