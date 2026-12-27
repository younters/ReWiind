#![cfg_attr(test, allow(clippy::unwrap_used))]

#[allow(dead_code)]
mod common;

use common::{Scratch, d, fixture, fixture_program, load_word, mtspr, put, x};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::{Command, Output},
};

fn checked(output: Output) -> Output {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn build(disc: &Path, dir: &Path, extra: &[&str]) -> Output {
    common::alchemii()
        .arg("build")
        .arg(disc)
        .arg("--out")
        .arg(dir)
        .arg("--storage")
        .arg(dir.with_extension("library"))
        .args(extra)
        .output()
        .unwrap()
}

#[test]
fn guest_can_invalidate_and_use_the_locked_cache() {
    let root = Scratch::new();
    let disc = root.path().join("extracted");
    let out = root.path().join("out");
    let mut code = Vec::new();

    // Identity-map the locked-cache window while LCE is still clear.
    load_word(&mut code, 4, 0xe000_0000);
    load_word(&mut code, 5, 0xe000_0002);
    code.extend([mtspr(5, 543), mtspr(5, 542)]);
    code.push(x(0, 0, 4, 470, false)); // dcbi

    load_word(&mut code, 5, alchemii_ppc::HID2_LCE);
    code.push(mtspr(5, 920));
    load_word(&mut code, 5, 0x1122_3344);
    code.extend([
        d(36, 5, 4, 0),          // stw at start of first line
        d(36, 5, 4, 28),         // stw at end of first line
        d(36, 5, 4, 32),         // stw in the next line
        0x1000_07ec | (4 << 11), // dcbz_l r0,r4
        d(32, 6, 4, 0),          // lwz
        d(32, 7, 4, 28),         // lwz
        x(6, 6, 7, 444, false),  // or
    ]);

    // Copy the second line to RAM, then into the first locked-cache line.
    load_word(&mut code, 7, 0x5000);
    load_word(&mut code, 8, 0xe000_0026); // one block, cache to RAM
    code.extend([mtspr(7, 922), mtspr(8, 923)]);
    load_word(&mut code, 8, 0xe000_0016); // one block, RAM to cache
    code.push(mtspr(8, 923));
    code.extend([
        d(32, 8, 4, 0),         // lwz
        x(8, 8, 5, 316, false), // xor against the original word
        x(6, 6, 8, 444, false), // or together the mismatches
        d(14, 5, 0, 0),
        mtspr(5, 920),          // disable LCE
        x(0, 0, 4, 470, false), // dcbi
        d(14, 3, 0, 42),
        x(3, 3, 6, 316, false), // result is 42 if all checks passed
        0x4400_0002,            // sc
    ]);

    fixture(root.path(), &code, &[]);
    checked(build(&disc, &out, &[]));
    for args in [&[][..], &["--fallback"][..]] {
        let run = checked(
            Command::new(out.join("alchemii-game"))
                .arg(&disc)
                .args(["--guest-result", "--max-cycles", "1000"])
                .args(args)
                .output()
                .unwrap(),
        );
        let stdout = String::from_utf8(run.stdout).unwrap();
        assert!(stdout.contains("result=42 "), "{stdout}");
        assert_eq!(
            stdout.contains("translated=0 "),
            !args.is_empty(),
            "{stdout}"
        );
    }
}

fn files(root: &Path) -> BTreeMap<std::path::PathBuf, Vec<u8>> {
    fn collect(root: &Path, dir: &Path, files: &mut BTreeMap<std::path::PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect(root, &path, files);
            } else {
                files.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut contents = BTreeMap::new();
    collect(root, root, &mut contents);
    contents
}

#[test]
fn builds_and_runs_a_headless_executable_with_atomic_caches() {
    let root = Scratch::new();
    let first = root.path().join("first");
    let second = root.path().join("second");
    // Program size is independent of the disc offset embedded in lis/ori.
    let data = 9u32.to_be_bytes();
    let preliminary = fixture(root.path(), &fixture_program(0), &data);
    let disc = root.path().join("disc.iso");
    let mut fixture = fixture(
        root.path(),
        &fixture_program(preliminary.payload_offset as u32),
        &data,
    );
    fixture.iso.resize(fixture.payload_offset + 32, 0);
    fs::write(&disc, &fixture.iso).unwrap();
    checked(build(&disc, &first, &[]));
    let run = checked(
        Command::new(first.join("alchemii-game"))
            .arg(&disc)
            .arg("--guest-result")
            .output()
            .unwrap(),
    );
    let stdout = String::from_utf8(run.stdout).unwrap();
    // 's' is 115, initialized word is 9, and the BSS word is zero.
    assert!(stdout.contains("result=124"), "{stdout}");
    assert!(stdout.contains("fallback=0"), "{stdout}");

    let inspect = |extra: &[&str]| {
        checked(
            common::alchemii()
                .arg("inspect")
                .arg(&disc)
                .args(extra)
                .output()
                .unwrap(),
        )
        .stdout
    };
    let text = String::from_utf8(inspect(&[])).unwrap();
    assert!(text.contains("PPSP00"));
    assert!(text.contains("some/unit.ReL"));
    let metadata: serde_json::Value = serde_json::from_slice(&inspect(&["--json"])).unwrap();
    assert_eq!(metadata["identity"]["identifier"], "PPSP00");
    assert_eq!(metadata["dol"]["entry"], common::ENTRY);
    assert_eq!(metadata["files"][1]["offset"], preliminary.payload_offset);

    let other = root.path().join("other.iso");
    let mut bytes = fixture.iso;
    bytes[0] = b'Z';
    fs::write(&other, &bytes).unwrap();
    let run = Command::new(first.join("alchemii-game"))
        .arg(&other)
        .output()
        .unwrap();
    assert!(!run.status.success());
    let stderr = String::from_utf8(run.stderr).unwrap();
    assert!(stderr.contains("PPSP00") && stderr.contains("ZPSP00"));
    bytes[0] = b'P';
    bytes[common::DOL_OFFSET + 0x100 + fixture_program(0).len() * 4 + 3] = 10;
    fs::write(&other, bytes).unwrap();
    let run = Command::new(first.join("alchemii-game"))
        .arg(&other)
        .output()
        .unwrap();
    assert!(!run.status.success());
    assert!(String::from_utf8_lossy(&run.stderr).contains("disc mismatch"));

    checked(build(&disc, &second, &[]));
    assert_eq!(
        files(&first.join("generated")),
        files(&second.join("generated"))
    );
    // Interrupted writers leave scratch directories. Even a file at a published
    // JSON path cannot be accepted if it is truncated.
    let abandoned = first.join(".cache/.directory-1-0.tmp/artifact");
    fs::create_dir_all(&abandoned).unwrap();
    fs::write(abandoned.join("partial"), b"interrupted").unwrap();
    let hit = checked(build(&disc, &first, &[]));
    let stderr = String::from_utf8(hit.stderr).unwrap();
    for stage in [1, 2, 4, 5] {
        assert!(
            stderr.contains(&format!("stage {stage}: cache hit")),
            "{stderr}"
        );
    }

    let wasm_path = Command::new("rustc")
        .args([
            "--print",
            "target-libdir",
            "--target",
            "wasm32-unknown-unknown",
        ])
        .output()
        .unwrap();
    let wasm_dir = std::str::from_utf8(&wasm_path.stdout).unwrap().trim();
    // The backend changes stage 4, even when the target libraries needed
    // by stage 5 are missing (05g §2). Stages 1 and 2 can reuse the native build;
    // stage 3 is quicker to do again than to store.
    let target = ["--target", "wasm32-unknown-unknown"];
    let output = build(&disc, &first, &target);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for stage in 1..=2 {
        assert!(
            stderr.contains(&format!("stage {stage}: cache hit")),
            "{stderr}"
        );
    }
    assert!(stderr.contains("stage 4: built"), "{stderr}");
    assert!(first.join("generated/wasm/shard000.o").is_file());
    assert!(!first.join("generated/llvm").exists());
    if !Path::new(wasm_dir).is_dir() {
        assert!(!output.status.success());
        assert!(
            stderr.contains("rustup target add wasm32-unknown-unknown"),
            "{stderr}"
        );
    } else {
        assert!(output.status.success(), "{stderr}");
        assert!(stderr.contains("stage 5: built"), "{stderr}");
        let wasm = fs::read(first.join("alchemii-game.wasm")).unwrap();
        assert_eq!(&wasm[..4], b"\0asm");
        let repeat = checked(build(&disc, &first, &target));
        let stderr = String::from_utf8_lossy(&repeat.stderr);
        for stage in 4..=5 {
            assert!(
                stderr.contains(&format!("stage {stage}: cache hit")),
                "{stderr}"
            );
        }
    }

    // An option affects emission and the toolchain stage. Earlier stages are reused.
    let output = checked(build(&disc, &first, &["--cycles", "2"]));
    let stderr = String::from_utf8(output.stderr).unwrap();
    for stage in 1..=2 {
        assert!(stderr.contains(&format!("stage {stage}: cache hit")));
    }
    for stage in 3..=5 {
        assert!(stderr.contains(&format!("stage {stage}: built")));
    }

    #[cfg(not(feature = "nod-formats"))]
    {
        let tree = checked(
            Command::new("cargo")
                .args(["tree", "--offline", "--no-default-features"])
                .current_dir(first.join("generated"))
                .output()
                .unwrap(),
        );
        assert!(!String::from_utf8_lossy(&tree.stdout).contains("nod v"));
    }
}

#[test]
fn direct_boot_places_bi2_below_the_reserved_fst() {
    use alchemii_disc::Disc;
    use alchemii_runtime::{Config, HardwareConfig, Host, Profile, desktop};

    struct HostWithoutDevices;
    impl Host for HostWithoutDevices {}

    let root = Scratch::new();
    let mut image = fixture(root.path(), &fixture_program(0), &[0; 4]).iso;
    image[0x440..0x2440].fill(0x9a);
    let fst_length = u32::from_be_bytes(image[0x428..0x42c].try_into().unwrap());
    let fst_limit = fst_length + 0x20;
    put(&mut image, 0x42c, fst_limit);
    let path = root.path().join("disc.iso");
    fs::write(&path, &image).unwrap();
    let mut disc = Disc::open(&path).unwrap();
    let config = Config::new(Profile::GameCube);
    let mut machine = desktop::boot(
        &mut disc,
        config,
        HardwareConfig {
            video_mode: 1,
            ..HardwareConfig::default()
        },
        Vec::new(),
        HostWithoutDevices,
    )
    .unwrap();
    let fst = (0x0180_0000 - fst_limit) & !31;
    let bi2 = fst - 0x2000;
    assert_eq!(machine.ram(0, 0x20).unwrap(), &image[..0x20]);
    assert_eq!(machine.ram(bi2, 0x2000).unwrap(), &image[0x440..0x2440]);
    assert_eq!(machine.ram(fst, fst_length as usize).unwrap(), disc.fst);
    for (address, value) in [
        (0x20, 0x0d15_ea5e),
        (0x24, 1),
        (0x28, 0x0180_0000),
        (0x2c, 1),
        (0x30, 0),
        (0x34, 0x8000_0000 | bi2),
        (0x38, 0x8000_0000 | fst),
        (0x3c, fst_limit),
        (0xcc, 1),
        (0xf0, 0x0180_0000),
        (0xf4, 0x8000_0000 | bi2),
        (0xf8, 162_000_000),
        (0xfc, 486_000_000),
    ] {
        assert_eq!(machine.ram(address, 4).unwrap(), &value.to_be_bytes());
    }
    assert_eq!(machine.cpu.pc, common::ENTRY);
    assert_eq!(machine.cpu.gpr[1], 0x816f_fff0);
}

#[test]
fn direct_boot_entry_can_push_a_frame_below_boot_data() {
    use alchemii_disc::Disc;
    use alchemii_runtime::{Config, HardwareConfig, Host, Profile, Stop, desktop};

    struct HostWithoutDevices;
    impl Host for HostWithoutDevices {}

    let root = Scratch::new();
    let path = root.path().join("disc.iso");
    let mut image = fixture(root.path(), &[0x9421_fff0, 0x4800_0000], &[0; 4]).iso;
    put(&mut image, 0x42c, 0x0020_0000);
    let below_bi2 = 0x815f_dff0;
    for (bss, expected) in [(0x8000_3050, below_bi2), (0x815f_df80, 0x815f_df70)] {
        put(&mut image, common::DOL_OFFSET + 0xd8, bss);
        put(&mut image, common::DOL_OFFSET + 0xdc, 0x80);
        fs::write(&path, &image).unwrap();
        let mut disc = Disc::open(&path).unwrap();
        let mut machine = desktop::boot(
            &mut disc,
            Config::new(Profile::GameCube),
            HardwareConfig::default(),
            Vec::new(),
            HostWithoutDevices,
        )
        .unwrap();
        assert_eq!(machine.cpu.gpr[1], expected);
        let physical = expected & 0x3fff_ffff;
        assert_eq!(machine.ram(physical - 16, 32).unwrap(), &[0; 32]);
        assert_eq!(machine.run(1), Stop::Budget);
        assert_eq!(machine.cpu.gpr[1], expected - 16);
        assert_eq!(
            machine.ram(physical - 16, 4).unwrap(),
            &expected.to_be_bytes()
        );
    }
}
