#![cfg_attr(test, allow(clippy::unwrap_used))]

#[allow(dead_code)]
mod common;

use common::{DOL_OFFSET, ENTRY, PAYLOAD, Scratch, fixture, put, rel};
use alchemii_disc::{Console, Disc, Identity, Rel};
use std::{fs, process::Command, sync::Arc};

#[test]
fn image_and_extracted_contents_match() {
    let root = Scratch::new();
    let generated = fixture(root.path(), &[0x4e80_0020], b"ABCD");
    let mut image = Disc::from_source(Box::new(Arc::<[u8]>::from(generated.iso.clone()))).unwrap();
    let mut directory = Disc::open(&root.path().join("extracted")).unwrap();
    assert_eq!(image.identity, directory.identity);
    assert_eq!(image.identity.identifier, "PPSP00");
    assert_eq!(image.identity.console, Console::GameCube);
    assert_eq!(image.identity.disc_number, 1);
    assert_eq!(image.identity.revision, 2);
    assert_eq!(image.dol, directory.dol);
    assert_eq!(image.dol.entry, ENTRY);
    assert_eq!(image.dol.sections.len(), 2);
    assert_eq!(image.dol_bytes, directory.dol_bytes);
    assert_eq!(image.modules, directory.modules);
    assert_eq!(image.modules[0].0, "some/unit.ReL");
    assert_eq!(image.modules[0].1.id, 7);
    assert_eq!(image.files, directory.files);
    for disc in [&mut image, &mut directory] {
        let mut bytes = [0; 5];
        disc.read_file("sample.bin", 1, &mut bytes).unwrap();
        assert_eq!(&bytes, b"ample");
        let mut bytes = [0; PAYLOAD.len() + 2];
        disc.read(generated.payload_offset as u64 - 2, &mut bytes)
            .unwrap();
        assert_eq!(&bytes, b"\0\0sample!");
        let mut all = vec![0; generated.iso.len()];
        disc.read(0, &mut all).unwrap();
        assert_eq!(all, generated.iso);
        assert!(
            disc.read(u64::MAX, &mut bytes)
                .unwrap_err()
                .to_string()
                .contains("0xffffffffffffffff")
        );
        assert!(
            disc.read_file("sample.bin", PAYLOAD.len() as u64, &mut bytes)
                .is_err()
        );
    }
}

#[test]
fn malformed_metadata_is_rejected() {
    let root = Scratch::new();
    let generated = fixture(root.path(), &[0x4e80_0020], b"ABCD");
    for end in [2, 0x1800, generated.iso.len() - 1] {
        assert!(Disc::from_source(Box::new(generated.iso[..end].to_vec())).is_err());
    }
    for (offset, value) in [
        (0x1c, 1),
        (0x428, u32::MAX),
        (DOL_OFFSET, u32::MAX),
        (DOL_OFFSET + 0x48, 0x81ff_0000),
        (DOL_OFFSET + 0x48, 0xc000_3000),
    ] {
        let mut bytes = generated.iso.clone();
        put(&mut bytes, offset, value);
        assert!(
            Disc::from_source(Box::new(bytes)).is_err(),
            "variant at {offset:#x}"
        );
    }
    for version in 1..=3 {
        assert_eq!(Rel::parse(&rel(version)).unwrap().version, version);
    }
    let mut broken = rel(2);
    put(&mut broken, 0x10, u32::MAX);
    assert!(Rel::parse(&broken).is_err());
    let mut header = [0; 0x20];
    header[..6].copy_from_slice(b"PPSW00");
    put(&mut header, 0x18, 0x5d1c_9ea3);
    assert_eq!(Identity::parse(&header).unwrap().console, Console::Wii);
}

#[test]
fn inspect_reports_metadata() {
    let root = Scratch::new();
    fixture(root.path(), &[0x4e80_0020], b"ABCD");
    let inspect = |json| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_alchemii"));
        cmd.arg("inspect").arg(root.path().join("disc.iso"));
        if json {
            cmd.arg("--json");
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    let text = String::from_utf8(inspect(false)).unwrap();
    assert!(text.contains("GameCube PPSP00 disc 1 revision 2"));
    assert!(text.contains("DOL entry 0x80003100"));
    assert!(text.contains("REL 7 version 3 some/unit.ReL"));
    let json: serde_json::Value = serde_json::from_slice(&inspect(true)).unwrap();
    assert_eq!(json["identity"]["identifier"], "PPSP00");
    assert_eq!(json["dol"]["entry"], ENTRY);
    assert_eq!(json["modules"][0]["module"]["id"], 7);
    assert_eq!(json["files"][1]["size"], 7);
}

#[test]
fn extracted_wii_offsets_are_word_addressed() {
    let root = Scratch::new();
    let generated = fixture(root.path(), &[0x4e80_0020], b"ABCD");
    let extracted = root.path().join("extracted");
    let boot_path = extracted.join("sys/boot.bin");
    let fst_path = extracted.join("sys/fst.bin");
    let mut boot = std::fs::read(&boot_path).unwrap();
    let mut fst = std::fs::read(&fst_path).unwrap();
    let read =
        |file: &[u8], offset| u32::from_be_bytes(file[offset..offset + 4].try_into().unwrap());
    put(&mut boot, 0x18, 0x5d1c_9ea3);
    put(&mut boot, 0x1c, 0);
    fst.resize(fst.len().next_multiple_of(4), 0);
    for offset in [28, 40] {
        let words = read(&fst, offset) / 4;
        put(&mut fst, offset, words);
    }
    for offset in [0x420, 0x424] {
        let words = read(&boot, offset) / 4;
        put(&mut boot, offset, words);
    }
    put(&mut boot, 0x428, fst.len() as u32 / 4);
    put(&mut boot, 0x42c, fst.len() as u32 / 4);
    std::fs::write(boot_path, boot).unwrap();
    std::fs::write(fst_path, fst).unwrap();
    let mut disc = Disc::open(&extracted).unwrap();
    assert_eq!(disc.identity.console, Console::Wii);
    assert_eq!(disc.dol.entry, ENTRY);
    assert_eq!(disc.files[1].offset, generated.payload_offset as u64);
    let mut bytes = [0; PAYLOAD.len()];
    disc.read_file("sample.bin", 0, &mut bytes).unwrap();
    assert_eq!(&bytes, PAYLOAD);
}

#[cfg(not(feature = "nod-formats"))]
#[test]
fn key_free_reader_explains_optional_formats() {
    let mut header = vec![0; 0x440];
    header[..6].copy_from_slice(b"PPSW00");
    put(&mut header, 0x18, 0x5d1c_9ea3);
    let error = Disc::from_source(Box::new(header))
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("nod-formats") && error.contains("extract the disc"));
}

#[test]
fn discovery_classifies_jump_table_targets_and_rejects_invalid_candidates() {
    use common::{DATA, d, load_word, mtspr, x};
    let root = Scratch::new();
    let mut code = Vec::new();
    load_word(&mut code, 4, DATA);
    code.extend([
        d(14, 5, 0, 4),
        x(3, 4, 5, 23, false), // lwzx r3,r4,r5
        mtspr(3, 9),
        0x4e80_0420,     // bctr
        0xaabb_ccdd,     // data
        d(14, 3, 0, 11), // data with valid encoding
        d(14, 3, 0, 11),
        0x4e80_0020,
        d(14, 3, 0, 22),
        0x4e80_0020,
        0,
        x(3, 4, 5, 310, false), // a deliberately invalid entry, then eciwx
        0x4e80_0020,            // data that happens to be a plausible code pointer target
    ]);
    let data: Vec<u8> = [
        ENTRY + 8 * 4,
        ENTRY + 10 * 4,
        0x3860_0001,
        ENTRY + 12 * 4,
        ENTRY + 13 * 4,
        ENTRY + 14 * 4,
    ]
    .into_iter()
    .flat_map(u32::to_be_bytes)
    .collect();
    fixture(root.path(), &code, &data);
    let output = Command::new(env!("CARGO_BIN_EXE_alchemii"))
        .arg("inspect")
        .arg(root.path().join("disc.iso"))
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let stats = &json["discovery"];
    assert_eq!(stats["entry"], 2);
    assert_eq!(stats["branch"], 0);
    assert_eq!(stats["relocation"], 0);
    // The data pointer to the invalid word at slot 12 is a rejected candidate.
    assert_eq!(stats["data_pointer"], 4);
    assert_eq!(stats["jump_table"], 2);
    assert_eq!(stats["swept"], 1);
    assert_eq!(stats["invalid"].as_array().unwrap().len(), 0);
    assert_eq!(stats["unsupported"][0]["address"], ENTRY + 13 * 4);
    assert_eq!(stats["unsupported"][0]["instruction"], "eciwx");
    let report = &json["discovery_report"];
    assert_eq!(report["rejected_candidates"], 4);
    assert_eq!(report["rejected_words"], 4);
    assert_eq!(report["swept_functions"], 1);
    assert_eq!(report["swept_instructions"], 2);
    // Of 15 DOL slots, 13 are labeled code; the gap sweep takes the two data words at slots
    // 6 and 7 as code that runs into slot 8, slot 12 is rejected, and slot 14 is a data false
    // positive. The REL fixture has one true-positive slot and three rejected zero words.
    let reported = (stats["executable_bytes"].as_u64().unwrap()
        - stats["uncovered_executable_bytes"].as_u64().unwrap())
        / 4;
    assert_eq!(stats["discovered_instructions"], 15);
    assert_eq!(stats["decoded_instructions"], 14);
    assert_eq!(stats["uncovered_executable_bytes"], 16);
    assert_eq!(stats["invalid_encodings"], 0);
    assert_eq!(stats["unsupported_instructions"], 1);
    assert_eq!(
        stats["unsupported_mnemonics"],
        serde_json::json!({"eciwx": 1})
    );
    let out = root.path().join("classification");
    let result = Command::new(env!("CARGO_BIN_EXE_alchemii"))
        .arg("build")
        .arg(root.path().join("disc.iso"))
        .arg("--out")
        .arg(&out)
        .args(["--target", "alchemii-unknown-unknown"])
        .arg("--storage")
        .arg(root.path().join("library"))
        .output()
        .unwrap();
    assert!(!result.status.success());

    let mut true_positive = 0;
    let mut predicted = 0;
    let mut relevant = 0;
    for (i, truth) in [
        [
            true, true, true, true, true, true, false, false, true, true, true, true, true, true,
            false,
        ]
        .as_slice(),
        [true, false, false, false].as_slice(),
    ]
    .into_iter()
    .enumerate()
    {
        let file = out.join(format!("generated/src/entries{i}.bin"));
        let entries = fs::read(file).unwrap();
        assert_eq!(entries.len(), truth.len() * 4);
        for (entry, &is_code) in entries.as_chunks::<4>().0.iter().zip(truth) {
            let is_discovered = *entry != [0; 4];
            relevant += u64::from(is_code);
            predicted += u64::from(is_discovered);
            true_positive += u64::from(is_code && is_discovered);
        }
    }
    assert_eq!((predicted, relevant, true_positive), (15, 13, 12));
    assert_eq!(predicted, reported);
    println!("fixture precision {true_positive}/{predicted}, recall {true_positive}/{relevant}");
}

#[test]
fn discovery_skips_inline_data_after_a_call_and_sweeps_unreferenced_code() {
    use common::{branch, d, x};
    let root = Scratch::new();
    let code = [
        branch(0, 3, true), // bl over two literal words
        0x3f80_0000,
        0x1234_5678,
        x(3, 8, 0, 339, false), // mflr r3
        d(32, 4, 3, 0),         // lwz r4,0(r3)
        0x4e80_0020,            // blr
        d(14, 3, 3, 1),         // an unreferenced function: addi r3,r3,1
        0x4e80_0020,
        0,           // never an instruction
        0x6000_0000, // nop padding
        d(14, 5, 0, 1),
        0, // a candidate that runs into an invalid word
    ];
    fixture(root.path(), &code, &[0; 8]);
    let output = Command::new(env!("CARGO_BIN_EXE_alchemii"))
        .arg("inspect")
        .arg(root.path().join("disc.iso"))
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let report = &json["discovery_report"];
    assert_eq!(report["inline_data_words"], 2);
    assert_eq!(report["swept_functions"], 1);
    assert_eq!(report["swept_instructions"], 2);
    let out = root.path().join("build");
    let result = Command::new(env!("CARGO_BIN_EXE_alchemii"))
        .arg("build")
        .arg(root.path().join("disc.iso"))
        .arg("--out")
        .arg(&out)
        .args(["--target", "alchemii-unknown-unknown"])
        .arg("--storage")
        .arg(root.path().join("library"))
        .output()
        .unwrap();
    assert!(!result.status.success());
    let entries = fs::read(out.join("generated/src/entries0.bin")).unwrap();
    let discovered: Vec<bool> = entries
        .as_chunks::<4>()
        .0
        .iter()
        .map(|entry| *entry != [0; 4])
        .collect();
    assert_eq!(
        discovered,
        [
            true, false, false, true, true, true, true, true, false, false, false, false
        ]
    );
}

/// What a test starts without `--storage` gets the tests' folder, never the player's library.
#[test]
fn a_started_alchemii_never_opens_the_players_library() {
    let root = Scratch::new();
    let folder = root.path().join("tests");
    fs::create_dir_all(folder.join("Wii")).unwrap();
    fs::write(folder.join("Wii/library.json"), "not a library").unwrap();
    // Only reads, and from an empty home folder should the guard ever fail.
    let library = |tests: &std::path::Path| {
        Command::new(env!("CARGO_BIN_EXE_alchemii"))
            .arg("library")
            .env("ALCHEMII_TEST_DIRECTORY", tests)
            .env("HOME", root.path())
            .env("XDG_DATA_HOME", root.path())
            .env("APPDATA", root.path())
            .output()
            .unwrap()
    };
    assert!(library(&root.path().join("empty")).status.success());
    assert!(
        !library(&folder).status.success(),
        "Cargo before 1.94 doesn't tell a test's child programs from the player's app"
    );
}
