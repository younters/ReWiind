use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

pub const ENTRY: u32 = 0x8000_3100;
pub const DATA: u32 = 0x8000_3000;
pub const BSS: u32 = 0x8000_3050;
pub const DOL_OFFSET: usize = 0x2600;
pub const PAYLOAD: &[u8] = b"sample!";

/// The builds a translated-against-exact test compares: exact, Play v2, and Play v2 with every
/// region in the compact tier (spec 05c §8 item 1).
pub const PLAY_BUILDS: [(bool, Option<&str>); 3] =
    [(false, None), (true, None), (true, Some("compact"))];
pub const NAMED_PLAY_BUILDS: [(&str, bool, Option<&str>); 3] = [
    ("exact", false, None),
    ("play", true, None),
    ("compact", true, Some("compact")),
];

/// Whether our own compiler writes code for this system.
pub const OWN_COMPILER: bool = cfg!(all(
    target_arch = "aarch64",
    any(target_os = "macos", target_os = "linux")
));

/// The command line tool. Its native Play code comes from our own compiler where that can, as
/// in the libraries people play, and a function it refuses fails the test. `--compiler llvm`,
/// or `ALCHEMII_COMPILER` for a whole run of the tests, takes clang.
pub fn alchemii() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_alchemii"));
    if OWN_COMPILER && std::env::var_os("ALCHEMII_COMPILER").is_none() {
        command.env("ALCHEMII_COMPILER", "alchemii-strict");
    }
    command
}

/// The text of a module (`shard000`) that a build in `dir` compiled, by either compiler.
pub fn module_text(dir: &Path, name: &str) -> String {
    let llvm = dir.join("generated/llvm");
    fs::read_to_string(llvm.join(format!("{name}.ll")))
        .or_else(|_| fs::read_to_string(llvm.join(format!("{name}.ll.txt"))))
        .unwrap()
}

pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))
            .join("fixtures")
            .join(format!(
                "{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn put(file: &mut [u8], offset: usize, word: u32) {
    file[offset..offset + 4].copy_from_slice(&word.to_be_bytes());
}

/// Publish the probe result in the UART and LR, then loop at the test-exit vector.
pub fn finish_display_probe(code: &mut Vec<u32>) {
    load_word(code, 6, 0xcc00_6800);
    let store = |code: &mut Vec<u32>, offset, value| {
        load_word(code, 7, value);
        code.push(d(36, 7, 6, offset));
    };
    store(code, 0, 0);
    store(code, 0, 0x100);
    store(code, 0x10, 0xa001_0000);
    store(code, 0x0c, 0x35);
    for shift in [24, 28, 0] {
        // Encode each result nibble as a printable letter, starting at 'a'.
        code.push(21 << 26 | 3 << 21 | 7 << 16 | shift << 11 | 28 << 6 | 31 << 1);
        code.push(d(14, 7, 7, i32::from(b'a')));
        code.push(21 << 26 | 7 << 21 | 7 << 16 | 24 << 11 | 7 << 1);
        code.push(d(36, 7, 6, 0x10));
        store(code, 0x0c, 5);
    }
    store(code, 0x10, 0x0d00_0000);
    store(code, 0x0c, 5);
    load_word(code, 6, 0x8000_0000);
    load_word(code, 7, 0x4800_0000); // b .
    code.push(d(36, 7, 6, 0xc00));
    code.push(mtspr(3, 8)); // mtlr r3
    code.push(0x4400_0002); // sc
}

pub fn display_shell_probes(root: &Path, disc: &Path, exact: u32, play: u32) {
    use std::process::Command;

    let config = root.join("shell-probe.json");
    let report = root.join("shell-report.json");
    for (enabled, mode) in [
        ("ALCHEMII_DISPLAY_BROWSER", ["--target", "web"].as_slice()),
        ("ALCHEMII_DISPLAY_DESKTOP", ["--desktop"].as_slice()),
    ] {
        if std::env::var_os(enabled).is_none() {
            continue;
        }
        let browser = mode[0] == "--target";
        let out = root.join(if browser {
            "web-probe"
        } else {
            "desktop-probe"
        });
        let build = Command::new(env!("CARGO_BIN_EXE_alchemii"))
            .arg("build")
            .arg(disc)
            .arg("--out")
            .arg(&out)
            .arg("--storage")
            .arg(out.with_extension("library"))
            .arg("--no-translate")
            .args(mode)
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        for (selected, expected) in [(false, exact), (true, play)] {
            fs::write(&config, serde_json::json!({"play": selected}).to_string()).unwrap();
            if browser {
                let output = Command::new("node")
                    .arg(out.join("node-check.mjs"))
                    .arg(disc)
                    .arg(root.join("shell"))
                    .args(["--cycles", "2000000", "--config"])
                    .arg(&config)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            } else {
                let mut command = Command::new(out.join("alchemii-game"));
                command
                    .arg(disc)
                    .args(["--max-cycles", "2000000", "--no-audio", "--config"])
                    .arg(&config)
                    .arg("--storage")
                    .arg(root.join(if selected {
                        "desktop-play"
                    } else {
                        "desktop-exact"
                    }));
                if selected {
                    command.arg("--report").arg(&report);
                }
                let output = command.output().unwrap();
                assert!(
                    String::from_utf8_lossy(&output.stderr)
                        .contains("guest reached the cycle limit"),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let probe: String = [8, 4, 0]
                    .into_iter()
                    .map(|shift| char::from(b'a' + ((expected >> shift) & 15) as u8))
                    .collect();
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(stdout.lines().any(|line| line == probe), "{stdout}");
                if !selected {
                    continue; // Exact window runs expose the observation through the guest UART.
                }
            }
            let report: serde_json::Value =
                serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
            assert_eq!(report["lr"], expected);
            assert_eq!(report.get("play_display").is_some(), selected);
        }
    }
}

fn align(offset: usize, boundary: usize) -> usize {
    offset.next_multiple_of(boundary)
}

pub fn rel(version: u32) -> Vec<u8> {
    let mut file = vec![0; 0x70];
    put(&mut file, 0, 7);
    put(&mut file, 0xc, 2);
    put(&mut file, 0x10, 0x50);
    put(&mut file, 0x1c, version);
    file[0x30] = 1;
    put(&mut file, 0x58, 0x61);
    put(&mut file, 0x5c, 0x10);
    put(&mut file, 0x60, 0x4e80_0020); // blr
    file
}

pub struct Fixture {
    pub iso: Vec<u8>,
    pub payload_offset: usize,
}

pub fn fixture(root: &Path, code: &[u32], data: &[u8]) -> Fixture {
    fixture_with_data_address(root, code, data, DATA)
}

pub fn fixture_with_data_address(root: &Path, code: &[u32], data: &[u8], address: u32) -> Fixture {
    let mut dol = vec![0; 0x100];
    put(&mut dol, 0, 0x100);
    put(&mut dol, 0x48, ENTRY);
    put(&mut dol, 0x90, code.len() as u32 * 4);
    put(&mut dol, 0x1c, (0x100 + code.len() * 4) as u32);
    put(&mut dol, 0x64, address);
    put(&mut dol, 0xac, data.len() as u32);
    put(&mut dol, 0xd8, BSS);
    put(&mut dol, 0xdc, 12);
    put(&mut dol, 0xe0, ENTRY);
    dol.extend(code.iter().flat_map(|insn| insn.to_be_bytes()));
    dol.extend(data);
    let fst_offset = align(DOL_OFFSET + dol.len(), 32);
    let mut fst = vec![0; 48];
    fst.extend(b"some\0unit.ReL\0sample.bin\0");
    let rel_offset = align(fst_offset + fst.len(), 32);
    let rel = rel(3);
    let payload_offset = align(rel_offset + rel.len(), 32);
    put(&mut fst, 0, 0x0100_0000);
    put(&mut fst, 8, 4);
    put(&mut fst, 12, 0x0100_0000);
    put(&mut fst, 20, 3);
    put(&mut fst, 24, 5);
    put(&mut fst, 28, rel_offset as u32);
    put(&mut fst, 32, rel.len() as u32);
    put(&mut fst, 36, 14);
    put(&mut fst, 40, payload_offset as u32);
    put(&mut fst, 44, PAYLOAD.len() as u32);

    let mut boot = vec![0; 0x440];
    boot[..8].copy_from_slice(b"PPSP00\x01\x02");
    put(&mut boot, 0x1c, 0xc233_9f3d);
    put(&mut boot, 0x420, DOL_OFFSET as u32);
    put(&mut boot, 0x424, fst_offset as u32);
    put(&mut boot, 0x428, fst.len() as u32);
    put(&mut boot, 0x42c, fst.len() as u32);
    let bi2 = vec![0; 0x2000];
    let app = vec![0; 0x20];
    let components: [(&str, usize, &[u8]); 7] = [
        ("sys/boot.bin", 0, &boot),
        ("sys/bi2.bin", 0x440, &bi2),
        ("sys/apploader.img", 0x2440, &app),
        ("sys/main.dol", DOL_OFFSET, &dol),
        ("sys/fst.bin", fst_offset, &fst),
        ("files/some/unit.ReL", rel_offset, &rel),
        ("files/sample.bin", payload_offset, PAYLOAD),
    ];
    let mut iso = vec![0; payload_offset + PAYLOAD.len()];
    for (path, offset, bytes) in components {
        let path = root.join("extracted").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        iso[offset..offset + bytes.len()].copy_from_slice(bytes);
    }
    fs::write(root.join("disc.iso"), &iso).unwrap();
    Fixture {
        iso,
        payload_offset,
    }
}

pub fn d(op: u32, t: u32, a: u32, imm: i32) -> u32 {
    (op << 26) | (t << 21) | (a << 16) | (imm as u32 & 0xffff)
}

pub fn x(t: u32, a: u32, b: u32, xo: u32, rc: bool) -> u32 {
    (31 << 26) | (t << 21) | (a << 16) | (b << 11) | (xo << 1) | u32::from(rc)
}

pub fn mtspr(source: u32, spr: u32) -> u32 {
    x(source, spr & 31, spr >> 5, 467, false)
}

pub fn load_word(code: &mut Vec<u32>, register: u32, value: u32) {
    code.push(d(15, register, 0, (value >> 16) as i32));
    code.push(d(24, register, register, (value & 0xffff) as i32));
}

pub fn branch(from: usize, to: usize, link: bool) -> u32 {
    0x4800_0000 | (((to as i32 - from as i32) * 4) as u32 & 0x03ff_fffc) | u32::from(link)
}

pub fn disc_read(code: &mut Vec<u32>, payload_offset: u32, destination: u32, size: u32) {
    load_word(code, 9, 0xcc00_6000);
    for (register, value) in [
        (0x08, 0xa800_0000),
        (0x0c, payload_offset / 4),
        (0x14, destination),
    ] {
        load_word(code, 3, value);
        code.push(d(36, 3, 9, register));
    }
    load_word(code, 3, size);
    code.extend([d(36, 3, 9, 0x10), d(36, 3, 9, 0x18)]);
    code.extend([d(14, 3, 0, 3), d(36, 3, 9, 0x1c)]);
    let wait = code.len();
    code.extend([d(32, 3, 9, 0x1c), d(28, 3, 3, 1)]);
    code.push(0x4082_0000 | (((wait as i32 - code.len() as i32) * 4) as u32 & 0xfffc));
}

pub fn fixture_program(payload_offset: u32) -> Vec<u32> {
    let mut code = Vec::new();
    disc_read(&mut code, payload_offset, 0x3500, 32);
    code.push(d(15, 4, 0, 0x8000));
    code.extend([
        d(34, 3, 4, 0x3500),
        d(32, 5, 4, 0x3000),
        d(32, 6, 4, 0x3050),
        x(3, 3, 5, 266, false),
        x(3, 3, 6, 266, false),
        0x4400_0002, // sc, inspected by the host's phase 1 test runner
    ]);
    code
}
