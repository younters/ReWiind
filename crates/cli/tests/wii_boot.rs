#![cfg_attr(test, allow(clippy::unwrap_used))]

#[allow(dead_code)]
mod common;

use common::{Scratch, d, fixture_with_data_address, load_word, put, x};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn make_wii(root: &Path, code: &[u32], handler: Option<(u32, &[u32])>) {
    let mut data = 0x1234_5678u32.to_be_bytes().to_vec();
    if let Some((_, words)) = handler {
        data.extend(words.iter().flat_map(|word| word.to_be_bytes()));
    }
    fixture_with_data_address(root, code, &data, 0x9000_4000);
    let sys = root.join("extracted/sys");
    let boot_path = sys.join("boot.bin");
    let fst_path = sys.join("fst.bin");
    let dol_path = sys.join("main.dol");
    let mut boot = fs::read(&boot_path).unwrap();
    let mut fst = fs::read(&fst_path).unwrap();
    let mut dol = fs::read(&dol_path).unwrap();
    fst.resize(fst.len().next_multiple_of(4), 0);
    let fst_size = fst.len() as u32;
    let word =
        |bytes: &[u8], index| u32::from_be_bytes(bytes[index..index + 4].try_into().unwrap());
    for offset in [28, 40] {
        let file_offset = word(&fst, offset);
        put(&mut fst, offset, file_offset / 4);
    }
    for offset in [0x420, 0x424] {
        let disc_offset = word(&boot, offset);
        put(&mut boot, offset, disc_offset / 4);
    }
    // Reserve more boot memory than the FST needs.
    put(&mut boot, 0x428, fst_size / 4);
    put(&mut boot, 0x42c, 0x100 / 4);
    put(&mut boot, 0x18, 0x5d1c_9ea3);
    put(&mut boot, 0x1c, 0);
    put(&mut dol, 0x48, 0x8000_4000);
    put(&mut dol, 0xe0, 0x8000_4000);
    if let Some((address, words)) = handler {
        // The fixture has already placed the FST after the complete DOL.
        let size = words.len() as u32 * 4;
        let offset = dol.len() as u32 - size;
        put(&mut dol, 4, offset);
        put(&mut dol, 0x4c, address);
        put(&mut dol, 0x94, size);
        put(&mut dol, 0xac, 4);
    }
    let mut bi2 = vec![0; 0x2000];
    put(&mut bi2, 0, 0xb102_0001);
    fs::write(sys.join("bi2.bin"), bi2).unwrap();
    fs::write(boot_path, boot).unwrap();
    fs::write(fst_path, fst).unwrap();
    fs::write(dol_path, dol).unwrap();
}

#[test]
fn mem2_arena_and_ipc_follow_the_boot_ios() {
    use alchemii_disc::{Disc, Wad, WadContent};
    use alchemii_runtime::{Config, HardwareConfig, Host, Profile, desktop::boot};

    struct EmptyHost;
    impl Host for EmptyHost {}

    let root = Scratch::new();
    make_wii(root.path(), &[0x4800_0000], None);
    let mut disc = Disc::open(&root.path().join("extracted")).unwrap();
    let check = |disc: &mut Disc, hardware: HardwareConfig, ios: u32, end: u32, ipc: u32| {
        let version = (ios << 16) | u32::from(hardware.ios_revision);
        let mut machine =
            boot(disc, Config::new(Profile::Wii), hardware, vec![], EmptyHost).unwrap();
        for (address, value) in [
            (0x3118, 0x0400_0000),
            (0x311c, 0x0400_0000),
            (0x3120, end),
            (0x3124, 0x9000_0800),
            (0x3128, ipc),
            (0x3130, ipc),
            (0x3134, end),
            (0x3140, version),
            (0x3188, version),
        ] {
            assert_eq!(
                machine.ram(address, 4).unwrap(),
                value.to_be_bytes(),
                "IOS{ios} at {address:#x}"
            );
        }
    };
    let ios55 = HardwareConfig {
        ios_number: 55,
        ios_revision: 1,
        ..HardwareConfig::default()
    };
    assert_eq!(disc.ios_number, None);
    check(
        &mut disc,
        HardwareConfig::default(),
        58,
        0x9340_0000,
        0x933e_0000,
    );
    check(&mut disc, ios55.clone(), 55, 0x9360_0000, 0x935e_0000);

    // Disc and channel title metadata both take precedence over the configured IOS.
    for (number, hardware, end, ipc) in [
        (55, HardwareConfig::default(), 0x9360_0000, 0x935e_0000),
        (56, ios55, 0x9340_0000, 0x933e_0000),
    ] {
        disc.ios_number = Some(number);
        check(&mut disc, hardware.clone(), number.into(), end, ipc);
        let mut channel = Disc::from_wad(Wad {
            title: 0x0001_0002_5445_5354,
            group: *b"01",
            ios_number: number,
            metadata: vec![0; 0x1e4],
            ticket: vec![0; 0x2a4],
            contents: vec![WadContent {
                id: 5,
                index: 1,
                shared: false,
                sha1: [0; 20],
                bytes: disc.dol_bytes.clone(),
            }],
            footer: Vec::new(),
        })
        .unwrap();
        check(&mut channel, hardware, number.into(), end, ipc);
    }
}

#[test]
fn extracted_wii_build_and_fresh_process_boot() {
    let root = Scratch::new();
    let mut code = Vec::new();
    let mut failure_branches = Vec::new();

    load_word(&mut code, 4, 0x8000_0000);
    load_word(&mut code, 6, 0x9000_0000);
    load_word(&mut code, 7, 0xd000_0000);
    load_word(&mut code, 8, 0xc000_0000);
    load_word(&mut code, 9, 0x817f_df00);
    load_word(&mut code, 10, 0x817f_ff00);
    load_word(&mut code, 11, 0xcafe_babe);
    load_word(&mut code, 12, 0x89ab_cdef);
    code.extend([
        d(36, 11, 6, 0x5000),
        d(36, 12, 6, 0x5004),
        d(36, 11, 8, 0x5000),
    ]);
    for base in [6, 7] {
        code.extend([d(32, 5, base, 0x5000), d(32, 13, base, 0x5004)]);
        for (actual, expected) in [(5, 11), (13, 12)] {
            code.push(x(0, actual, expected, 0, false)); // cmpw
            failure_branches.push(code.len());
            code.push(0);
        }
    }
    for (base, offset, expected) in [
        (4, 0, 0x5050_5350),
        (4, 0x18, 0x5d1c_9ea3),
        (4, 0x20, 0x0d15_ea5e),
        (4, 0x24, 1),
        (4, 0x28, 0x0180_0000),
        (4, 0x2c, 0x23),
        (4, 0x30, 0),
        (4, 0x34, 0x817f_df00),
        (4, 0x38, 0x817f_ff00),
        (4, 0x3c, 0x100),
        (4, 0xcc, 0),
        (4, 0xf0, 0x0180_0000),
        (4, 0xf4, 0x817f_df00),
        (4, 0xf8, 243_000_000),
        (4, 0xfc, 729_000_000),
        (4, 0x3100, 0x0180_0000),
        (4, 0x3104, 0x0180_0000),
        (4, 0x3108, 0x8180_0000),
        (4, 0x310c, 0),
        (4, 0x3110, 0x817f_df00),
        (4, 0x3114, 0),
        (4, 0x3118, 0x0400_0000),
        (4, 0x311c, 0x0400_0000),
        (4, 0x3120, 0x9340_0000),
        (4, 0x3124, 0x9000_0800),
        (4, 0x3128, 0x933e_0000),
        (4, 0x3130, 0x933e_0000),
        (4, 0x3134, 0x9340_0000),
        (4, 0x3138, 0x11),
        (4, 0x3140, (58 << 16) | 0x1920),
        (4, 0x3144, 0x0006_2507),
        (4, 0x3158, 0x0000_ff16),
        (4, 0x315c, 0x8000_0000),
        (4, 0x3180, 0x5050_5350),
        (4, 0x3184, 0x8000_0000),
        (4, 0x3188, (58 << 16) | 0x1920),
        (4, 0x5000, 0xcafe_babe),
        (6, 0x4000, 0x1234_5678),
        (7, 0x5000, 0xcafe_babe),
        (9, 0, 0xb102_0001),
        (10, 8, 4),
    ] {
        code.push(d(32, 5, base, offset));
        load_word(&mut code, 3, expected);
        code.push(x(0, 5, 3, 0, false)); // cmpw
        failure_branches.push(code.len());
        code.push(0);
    }
    for (spr, expected) in [(287, 0x0008_7102), (1011, 0x8200_0000)] {
        code.push(x(5, spr & 31, spr >> 5, 339, false)); // mfspr
        load_word(&mut code, 3, expected);
        code.push(x(0, 5, 3, 0, false));
        failure_branches.push(code.len());
        code.push(0);
    }
    load_word(&mut code, 7, 0x1000_0800);
    for xo in [86, 470, 54, 278, 246] {
        code.push(x(0, 0, 7, xo, false));
    }
    // Submit an open of the empty path at 0x6100 and wait for its reply.
    load_word(&mut code, 4, 0x8000_6000);
    load_word(&mut code, 5, 0xcd00_0000);
    code.extend([
        d(14, 6, 0, 1),
        d(36, 6, 4, 0),
        d(36, 6, 4, 16),
        d(14, 7, 0, 0x6100),
        d(36, 7, 4, 12),
        d(14, 7, 0, 0x6000),
        d(36, 7, 5, 0),
        d(36, 6, 5, 4),
        d(32, 7, 5, 4),
        d(28, 7, 7, 4), // andi. r7,r7,4
        0x4182_fff8,    // beq to the status read
    ]);
    // Open ES and ask it for the extracted disc's synthesized title ID.
    load_word(&mut code, 7, 0x2f64_6576); // /dev
    code.push(d(36, 7, 4, 0x100));
    load_word(&mut code, 7, 0x2f65_7300); // /es + NUL
    code.extend([
        d(36, 7, 4, 0x104),
        d(36, 6, 4, 0),
        d(14, 7, 0, 15), // Clear acknowledgement and reply, relaunch, execute.
        d(36, 7, 5, 4),
        d(32, 7, 5, 4),
        d(28, 7, 7, 4),
        0x4182_fff8,
        d(32, 7, 4, 4),
        x(0, 7, 0, 0, false), // cmpw r7,r0 (r0 is zero)
    ]);
    failure_branches.push(code.len());
    code.push(0);
    code.extend([
        d(14, 7, 0, 7),
        d(36, 7, 4, 0),
        d(36, 0, 4, 8),
        d(14, 7, 0, 0x20),
        d(36, 7, 4, 12),
        d(36, 0, 4, 16),
        d(36, 6, 4, 20),
        d(14, 7, 0, 0x6200),
        d(36, 7, 4, 24),
        d(14, 7, 0, 0x6300),
        d(36, 7, 4, 0x200),
        d(14, 7, 0, 8),
        d(36, 7, 4, 0x204),
        d(14, 7, 0, 15),
        d(36, 7, 5, 4),
        d(32, 7, 5, 4),
        d(28, 7, 7, 4),
        0x4182_fff8,
    ]);
    for (offset, expected) in [(4, 0), (0x300, 0x0001_0000), (0x304, 0x5050_5350)] {
        code.push(d(32, 7, 4, offset));
        load_word(&mut code, 3, expected);
        code.push(x(0, 7, 3, 0, false));
        failure_branches.push(code.len());
        code.push(0);
    }
    code.extend([d(14, 3, 0, 42), 0x4400_0002]);
    for (index, from) in failure_branches.into_iter().enumerate() {
        code[from] = 0x4082_0000 | ((code.len() - from) as u32 * 4);
        code.extend([d(14, 3, 0, 100 + index as i32), 0x4400_0002]);
    }
    make_wii(root.path(), &code, None);
    let disc = root.path().join("extracted");
    let out = root.path().join("out");
    build(&disc, &out, false);
    let fallback = root.path().join("fallback");
    build(&disc, &fallback, true);
    let generated: Vec<_> = fs::read_dir(fallback.join("generated/src"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(generated.len(), 2);
    assert!(
        generated
            .iter()
            .all(|name| matches!(name.to_str(), Some("main.rs" | "lib.rs")))
    );

    let translated_report = root.path().join("translated.json");
    let fallback_report = root.path().join("fallback.json");
    let run = |dir: &Path, report: Option<&Path>| {
        let mut command = Command::new(dir.join("alchemii-game"));
        command
            .arg(&disc)
            .args(["--headless", "--guest-result", "--max-cycles", "400000"]);
        if let Some(path) = report {
            command.arg("--report").arg(path);
        }
        checked(command.output().unwrap())
    };
    let stdout = run(&out, Some(&translated_report));
    let stdout_with_report = stdout.clone();
    let without_report = run(&out, None);
    // The wall time is printed on the result line and is outside guest state.
    assert_eq!(
        stdout.split(" guest_seconds=").next(),
        without_report.split(" guest_seconds=").next()
    );
    assert!(
        stdout.contains("result=42 ") && stdout.contains("fallback=0"),
        "{stdout}"
    );
    let stdout = run(&fallback, Some(&fallback_report));
    assert!(
        stdout.contains("result=42 ") && stdout.contains("translated=0"),
        "{stdout}"
    );

    let mut translated = read_report(&translated_report);
    let mut fallback = read_report(&fallback_report);
    assert_eq!(translated["translated"], fallback["fallback"]);
    assert_eq!(translated["fallback"], 0);
    assert_eq!(fallback["translated"], 0);
    let transport = translated["transport"].as_array().unwrap();
    assert_eq!(transport.len(), 3);
    assert!(
        transport[0]
            .as_str()
            .unwrap()
            .ends_with("open path=\"\" mode=1 result=-101")
    );
    assert!(
        transport[1]
            .as_str()
            .unwrap()
            .ends_with("open path=\"/dev/es\" mode=1 result=0")
    );
    assert!(
        transport[2]
            .as_str()
            .unwrap()
            .contains("path=\"/dev/es\" request=32")
    );
    assert!(transport[2].as_str().unwrap().ends_with("result=0"));
    // Standard output is every transport line, in order, then the result line, and nothing
    // else: the transport log the spec 03a checks read.
    let printed: Vec<&str> = stdout_with_report.lines().collect();
    let (result, logged) = printed.split_last().unwrap();
    assert_eq!(
        logged,
        transport
            .iter()
            .map(|line| line.as_str().unwrap())
            .collect::<Vec<_>>()
    );
    assert!(result.starts_with("result=42 cycles="), "{result}");
    for report in [&mut translated, &mut fallback] {
        let report = report.as_object_mut().unwrap();
        report.remove("translated");
        report.remove("fallback");
        report.remove("fallback_by_reason");
    }
    assert_eq!(translated, fallback);
}

fn build(disc: &Path, out: &Path, fallback: bool) {
    let mut build = common::alchemii();
    build
        .arg("build")
        .arg(disc)
        .arg("--out")
        .arg(out)
        .arg("--storage")
        .arg(out.with_extension("library"));
    if fallback {
        build.arg("--no-translate");
    }
    checked(build.output().unwrap());
}

fn checked(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn read_report(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn headless_report_and_exception_storm() {
    const ENTRY: u32 = 0x8000_4000;
    const STACK: u32 = 0x8000_7000;
    const RETURN: u32 = 0x8000_1234;
    const UNCLAIMED: u32 = 0x0c00_f000;
    const SAMPLES: u64 = 65_536;
    let root = Scratch::new();
    let mut code = Vec::new();
    load_word(&mut code, 1, STACK);
    load_word(&mut code, 4, STACK + 0x20);
    load_word(&mut code, 5, RETURN);
    code.extend([d(36, 4, 1, 0), d(36, 5, 4, 4)]);
    code.push(x(5, 8, 0, 467, false)); // mtlr r5
    load_word(&mut code, 6, 0xcc00_f000);
    let unclaimed_pc = ENTRY + code.len() as u32 * 4;
    code.extend([d(32, 7, 6, 0), d(32, 7, 6, 0)]);
    load_word(&mut code, 6, 0xcc00_3000);
    code.push(d(32, 7, 6, 0x2c));
    let last_read_pc = ENTRY + code.len() as u32 * 4;
    code.push(d(40, 7, 6, 0x2c)); // lhz: high half of the revision word
    load_word(&mut code, 6, 0xcc00_8000);
    code.push(d(36, 7, 6, 0));
    load_word(&mut code, 6, 0x4000_0000);
    let fault_pc = ENTRY + code.len() as u32 * 4;
    let fault_cycle = code.len() + 1;
    code.push(d(32, 7, 6, 0)); // DSI: no matching BAT
    load_word(&mut code, 7, (3 * SAMPLES) as u32);
    code.push(x(7, 9, 0, 467, false)); // mtctr r7
    let before_loop = code.len() as u64 + 4; // Four DSI handler instructions
    let loop_pc = ENTRY + code.len() as u32 * 4;
    code.push(0x4200_0000); // bdnz to the same PC
    code.extend([d(32, 7, 6, 0); 16]); // Fill the ordered sample list with DSIs.
    code.push(d(14, 1, 0, 0)); // Clear SP so later samples have no back-chain.
    code.extend([x(6, 8, 0, 467, false), 0x4e80_0020]); // ISI: branch to unmapped EA
    make_wii(
        root.path(),
        &code,
        Some((
            0x8000_0300,
            &[
                x(7, 26, 0, 339, false), // mfsrr0
                d(14, 7, 7, 4),
                x(7, 26, 0, 467, false), // mtsrr0
                0x4c00_0064,             // rfi
            ],
        )),
    );
    let disc = root.path().join("extracted");
    let out = root.path().join("out");
    build(&disc, &out, true);
    let report = root.path().join("report.json");
    let run = |cycles, report: Option<&Path>, label: &str, samples: bool| {
        let mut command = Command::new(out.join("alchemii-game"));
        command
            .arg(&disc)
            .arg("--max-cycles")
            .arg(format!("{cycles}"))
            .arg("--result")
            .arg(root.path().join(label));
        if let Some(path) = report {
            command.arg("--report").arg(path);
            if samples {
                command.arg("--report-samples");
            }
        }
        command.output().unwrap()
    };
    let cycles = 2 * SAMPLES + 1;
    checked(run(cycles, Some(&report), "frames.json", true));
    checked(run(cycles, None, "frames-no-report.json", false));
    assert_eq!(
        fs::read(root.path().join("frames.json")).unwrap(),
        fs::read(root.path().join("frames-no-report.json")).unwrap()
    );
    let fault_sample = json!({
        "cycle": fault_cycle, "vector": 0x300, "srr0": fault_pc,
        "srr1": 0x2032, "dar": 0x4000_0000, "dsisr": 0x4000_0000,
        "back_chain": [RETURN],
    });
    let mut observed = read_report(&report);
    let fields = observed.as_object_mut().unwrap();
    for field in [
        "transport_summary",
        "fs_failures",
        "es_failures",
        "unbound_sections",
    ] {
        assert_eq!(fields.remove(field), Some(json!([])));
    }
    assert_eq!(
        fields.remove("unknown_extension_keys"),
        Some(json!([0, 0, 0, 0]))
    );
    assert_eq!(
        fields.remove("fallback_by_reason"),
        Some(json!({
            "not_discovered": cycles, "unbound_module": 0, "invalidated": 0,
            "not_open_coded": 0, "forced": 0,
        }))
    );
    assert_eq!(
        observed,
        json!({
            "cycles": cycles, "translated": 0, "fallback": cycles,
            "pc": loop_pc, "lr": RETURN, "sp": STACK, "msr": 0x2032,
            "back_chain": [RETURN],
            "exception_counts": {"768": 1},
            "exceptions": [fault_sample.clone()],
            "first_exceptions": {"768": fault_sample},
            "samples_collected": true,
            "pc_sample_interval": SAMPLES,
            "sampled_pcs": [{"pc": loop_pc, "count": 2}, {"pc": ENTRY, "count": 1}],
            "transport": [],
            "device_reads": [{"address": 0x0c00_302c, "count": 2, "last_value": 0x2000, "last_pc": last_read_pc}],
            "device_reads_before_first_dsi": [
                {"address": 0x0c00_302c, "cycle": (last_read_pc - ENTRY) / 4 - 1, "pc": last_read_pc - 4, "value": 0x2000_0000},
                {"address": 0x0c00_302c, "cycle": (last_read_pc - ENTRY) / 4, "pc": last_read_pc, "value": 0x2000},
            ],
            "dsp_uploads": [], "dsp_program_mails": [], "hci_commands": [],
            "dsp_execution": {
                "instructions": 0, "skipped": 0, "cpu_mail_sent": 0, "cpu_mail_taken": 0,
                "dsp_mail_sent": 0, "dsp_mail_taken": 0, "cpu_interrupts_sent": 0,
                "cpu_interrupts_taken": 0, "dsp_interrupts_sent": 0, "dsp_interrupts_cleared": 0,
                "unmapped_dma": 0, "unassigned": {}, "stack_range": [], "irom": {},
            },
            "bluetooth": {"counts": {}, "first": [], "report_modes": {}},
            "dsp_unknown_loader_commands": [], "dsp_unmapped_uploads": 0, "dsp_unmapped_aux_transfers": 0,
            "unclaimed": {(UNCLAIMED.to_string()): {"count": 2, "first_pc": unclaimed_pc}},
            "fifo_bytes": 4,
            "graphics": {"fifo_blocks": 0, "commands": {}, "draws": 0, "vertices": 0, "pixels": 0, "fog_range_ignored": 0, "copies": 0,
                "display_lists": 0, "stream_errors": 0, "finish": 0, "token": 0, "bp_52": []},
            "frames": 0,
        })
    );

    // A plain report leaves out the two sample sets and keeps every other field. The
    // sample sets are the only part that changes how a run executes.
    let plain = root.path().join("plain.json");
    checked(run(cycles, Some(&plain), "frames-plain.json", false));
    assert_eq!(
        fs::read(root.path().join("frames.json")).unwrap(),
        fs::read(root.path().join("frames-plain.json")).unwrap()
    );
    let mut plain = read_report(&plain);
    let mut sampled = read_report(&report);
    assert_eq!(plain["samples_collected"], json!(false));
    for field in [
        "pc_sample_interval",
        "sampled_pcs",
        "device_reads",
        "device_reads_before_first_dsi",
    ] {
        assert!(plain.as_object_mut().unwrap().remove(field).is_none());
        assert!(sampled.as_object_mut().unwrap().remove(field).is_some());
    }
    plain.as_object_mut().unwrap().remove("samples_collected");
    sampled.as_object_mut().unwrap().remove("samples_collected");
    assert_eq!(plain, sampled);

    // A longer run reaches the ISI and program exception vectors, which are empty.
    let output = run(4 * SAMPLES, Some(&report), "storm-frames.json", true);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("exception storm: first exception Storage { address: 1073741824, cause: 1073741824, instruction: true } at 0x40000000"),
        "{stderr}"
    );
    assert_eq!(
        read_report(&root.path().join("storm-frames.json")),
        json!([])
    );
    let report = read_report(&report);
    assert!(
        report["termination_error"]
            .as_str()
            .unwrap()
            .starts_with("exception storm:")
    );
    assert_eq!(
        report["cycles"],
        before_loop + 3 * SAMPLES + 16 * 5 + 1 + 2 + 1 + 1000
    );
    assert_eq!(
        report["exception_counts"],
        json!({"768": 17, "1024": 1, "1792": 1000})
    );
    let samples = report["exceptions"].as_array().unwrap();
    assert_eq!(samples.len(), 16);
    assert!(
        samples
            .iter()
            .all(|sample| sample["vector"] == 0x300 && sample["back_chain"] == json!([RETURN]))
    );
    assert_eq!(report["first_exceptions"]["768"], fault_sample);
    assert_eq!(report["first_exceptions"]["1024"]["srr0"], 0x4000_0000);
    assert_eq!(report["first_exceptions"]["1024"]["back_chain"], json!([]));
    assert_eq!(report["first_exceptions"]["1792"]["srr0"], 0x400);
}

mod storage_program {
    use super::*;

    pub(super) const BLOCK: u32 = 0x6000;
    pub(super) const PATH: u32 = 0x6100;
    pub(super) const ATTR: u32 = 0x6200;
    pub(super) const DATA: u32 = 0x6300;
    pub(super) fn bytes(code: &mut Vec<u32>, address: u32, value: &[u8]) {
        for (index, chunk) in value.chunks(4).enumerate() {
            let mut word = [0; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            load_word(code, 7, u32::from_be_bytes(word));
            code.push(d(36, 7, 4, (address - BLOCK) as i32 + 4 * index as i32));
        }
    }
    pub(super) fn request(code: &mut Vec<u32>, command: u32, fd: u32, args: [u32; 5]) {
        prepare(code, command, fd, args);
        submit(code);
    }
    pub(super) fn prepare(code: &mut Vec<u32>, command: u32, fd: u32, args: [u32; 5]) {
        for (index, value) in [command, 0, fd].into_iter().chain(args).enumerate() {
            load_word(code, 7, value);
            code.push(d(36, 7, 4, index as i32 * 4));
        }
    }
    pub(super) fn submit(code: &mut Vec<u32>) {
        code.extend([
            d(14, 7, 0, BLOCK as i32),
            d(36, 7, 5, 0),
            d(14, 7, 0, 15),
            d(36, 7, 5, 4),
            d(32, 7, 5, 4),
            d(28, 7, 7, 4),
            0x4182_fff8,
            d(32, 8, 4, 4),
        ]);
    }
    pub(super) fn open(code: &mut Vec<u32>, name: &[u8]) {
        bytes(code, PATH, name);
        request(code, 1, 0, [PATH, 3, 0, 0, 0]);
    }
    pub(super) fn compare(code: &mut Vec<u32>, register: u32, expected: u32) -> usize {
        load_word(code, 7, expected);
        code.push(x(0, register, 7, 0, false));
        let site = code.len();
        code.push(0);
        site
    }
    pub(super) fn branch(code: &mut [u32], at: usize, dest: usize) {
        code[at] = 0x4082_0000 | ((dest - at) as u32 * 4);
    }

    pub(super) fn launch(code: &mut Vec<u32>, title: u64) {
        open(code, b"/dev/es\0");
        bytes(code, DATA, &title.to_be_bytes());
        let mut vectors = Vec::new();
        for word in [DATA, 8, 0x6500u32, 0xd8] {
            vectors.extend(word.to_be_bytes());
        }
        bytes(code, 0x6400, &vectors);
        request(code, 7, 2, [8, 2, 0, 0x6400, 0]);
        // A successful launch does not return to the guest.
        code.extend([d(14, 3, 0, 99), 0x4400_0002]);
    }

    pub(super) fn new_code() -> Vec<u32> {
        let mut code = Vec::new();
        load_word(&mut code, 4, 0x8000_6000);
        load_word(&mut code, 5, 0xcd00_0000);
        code
    }
}

#[test]
fn display_defaults_wii_guest() {
    use storage_program::*;

    const SYSCONF: &str = "/shared2/sys/SYSCONF";
    const BUFFER: u32 = 0x8000;
    let mut code = new_code();
    load_word(&mut code, 6, 0xcc00_2000);
    code.push(d(40, 12, 6, 0x6e));
    open(&mut code, b"/shared2/sys/SYSCONF\0");
    let mut failures = vec![compare(&mut code, 8, 0)];
    request(&mut code, 3, 0, [BUFFER, 0x4000, 0, 0, 0]);
    failures.push(compare(&mut code, 8, 0x4000));
    load_word(&mut code, 9, 0x8000_0000 | BUFFER);
    code.extend([
        d(40, 10, 9, 0x3fde),     // Lookup word points to the entry in the offset list.
        x(10, 9, 10, 279, false), // lhzx
        d(14, 10, 10, 8),         // Skip the type/name-length byte and the name.
        x(11, 9, 10, 87, false),  // lbzx
        d(7, 12, 12, 2),          // Encode the cable and progressive observations in r12.
        x(12, 12, 11, 444, false),
        d(15, 9, 0, 0x8000),
        d(32, 9, 9, 0xcc), // The synthetic guest writes only in its PAL configuration.
        d(11, 0, 9, 0),
    ]);
    let skip_write = code.len();
    code.push(0);
    prepare(&mut code, 5, 0, [0; 5]);
    code.push(d(36, 10, 4, 12)); // Seek to the IPL.PGS byte.
    submit(&mut code);
    code.push(x(0, 8, 10, 0, false));
    failures.push(code.len());
    code.push(0);
    request(&mut code, 4, 0, [DATA, 1, 0, 0, 0]);
    failures.push(compare(&mut code, 8, 1));
    code[skip_write] = 0x4182_0000 | ((code.len() - skip_write) as u32 * 4);
    request(&mut code, 2, 0, [0; 5]);
    failures.push(compare(&mut code, 8, 0));
    code.push(d(14, 3, 12, 16));
    common::finish_display_probe(&mut code);
    let failed = code.len();
    code.push(d(14, 3, 0, -1));
    common::finish_display_probe(&mut code);
    for at in failures {
        branch(&mut code, at, failed);
    }

    let root = Scratch::new();
    make_wii(root.path(), &code, None);
    let disc = root.path().join("extracted");
    let out = root.path().join("out");
    build(&disc, &out, true);
    let config = root.path().join("config.json");
    let report = root.path().join("report.json");
    let record = SYSCONF.bytes().fold(String::from("n"), |mut name, byte| {
        use std::fmt::Write;
        write!(name, "{byte:02x}").unwrap();
        name
    });
    let run = |storage: &str, play, hardware: Value, cable, progressive| {
        fs::write(
            &config,
            json!({"hardware": hardware, "play": play}).to_string(),
        )
        .unwrap();
        let storage = root.path().join(storage);
        let stdout = checked(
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
                .arg("--storage")
                .arg(&storage)
                .output()
                .unwrap(),
        );
        let expected = 16 + 2 * cable + progressive;
        assert!(stdout.contains(&format!("result={expected} ")), "{stdout}");
        let report = read_report(&report);
        if play {
            assert_eq!(
                report["play_display"],
                json!({"cable_type": cable, "progressive": progressive != 0, "ipl_pgs": progressive}),
            );
        } else {
            assert!(report.get("play_display").is_none());
        }
        fs::read(storage.join(&record)).unwrap()
    };
    let exact_file = run("exact", false, json!({}), 0, 0);
    let play_file = run("play", true, json!({}), 1, 1);
    let pgs_position = {
        let read =
            |index| u16::from_be_bytes(play_file[index..index + 2].try_into().unwrap()) as usize;
        19 + read(19 + read(19 + 0x3fde)) + 8
    };
    assert_eq!(exact_file[pgs_position], 0);
    assert_eq!(play_file[pgs_position], 1);
    assert_eq!(
        run("override", true, json!({"progressive": false}), 1, 0)[pgs_position],
        0
    );
    assert_eq!(run("exact", true, json!({}), 1, 1), exact_file);
    assert_eq!(run("play", false, json!({}), 0, 1), play_file);
    assert_eq!(
        run("exact", false, json!({"progressive": true}), 0, 1),
        exact_file
    );
    assert_eq!(
        run("play", true, json!({"progressive": false}), 1, 0),
        play_file
    );
    let mut written = play_file;
    written[pgs_position] = 0;
    assert_eq!(run("play", true, json!({"video_mode": 1}), 1, 1), written);
    common::display_shell_probes(root.path(), &disc, 16, 19);
}

#[test]
fn named_storage_survives_a_fresh_process_and_interrupted_write() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    use storage_program::*;

    let mut code = Vec::new();
    let mut fail = Vec::new();
    load_word(&mut code, 4, 0x8000_6000);
    load_word(&mut code, 5, 0xcd00_0000);
    open(&mut code, b"/dev/fs\0");
    fail.push(compare(&mut code, 8, 0));
    open(&mut code, b"/Foo\0");
    let existing = compare(&mut code, 8, (-106i32) as u32);
    for (name, data) in [
        (b"/Foo\0".as_slice(), b"data"),
        (b"/foo\0", b"mine"),
        (b"/tmp/probe\0", b"temp"),
    ] {
        let mut attr = [0; 0x4a];
        attr[6..6 + name.len()].copy_from_slice(name);
        bytes(&mut code, ATTR, &attr);
        request(&mut code, 6, 0, [9, ATTR, 0x4a, 0, 0]);
        fail.push(compare(&mut code, 8, 0));
        open(&mut code, name);
        fail.push(compare(&mut code, 8, 1));
        bytes(&mut code, DATA, data);
        request(&mut code, 4, 1, [DATA, 4, 0, 0, 0]);
        fail.push(compare(&mut code, 8, 4));
        request(&mut code, 2, 1, [0; 5]);
        fail.push(compare(&mut code, 8, 0));
    }
    code.extend([d(14, 3, 0, 42), 0x4400_0002]);
    let next = code.len();
    branch(&mut code, existing, next);
    fail.push(compare(&mut code, 8, 1));
    for (name, expected) in [(b"/Foo\0", *b"data"), (b"/foo\0", *b"mine")] {
        if name[1] == b'f' {
            open(&mut code, name);
            fail.push(compare(&mut code, 8, 1));
        }
        request(&mut code, 3, 1, [DATA, 4, 0, 0, 0]);
        fail.push(compare(&mut code, 8, 4));
        code.push(d(32, 9, 4, (DATA - BLOCK) as i32));
        fail.push(compare(&mut code, 9, u32::from_be_bytes(expected)));
        request(&mut code, 2, 1, [0; 5]);
    }
    open(&mut code, b"/tmp/probe\0");
    fail.push(compare(&mut code, 8, (-106i32) as u32));
    open(&mut code, b"/Foo\0");
    fail.push(compare(&mut code, 8, 1));
    bytes(&mut code, DATA, b"oops");
    request(&mut code, 4, 1, [DATA, 4, 0, 0, 0]);
    code.push(0x4800_0000);
    let failed = code.len();
    code.extend([d(14, 3, 0, 99), 0x4400_0002]);
    for at in fail {
        branch(&mut code, at, failed);
    }

    let root = Scratch::new();
    make_wii(root.path(), &code, None);
    let disc = root.path().join("extracted");
    let out = root.path().join("out");
    let storage = root.path().join("storage");
    build(&disc, &out, true);
    let command = || {
        let mut command = Command::new(out.join("alchemii-game"));
        command.arg(&disc).arg("--storage").arg(&storage).args([
            "--max-cycles",
            "300000000",
            "--guest-result",
        ]);
        command
    };
    assert!(checked(command().output().unwrap()).contains("result=42 "));
    for _ in 0..2 {
        let mut child = command().stdout(Stdio::piped()).spawn().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        let mut verified = false;
        while stdout.read_line(&mut line).unwrap() > 0 {
            if line.contains("command=4 fd=1 path=\"/Foo\" length=4 result=4") {
                verified = true;
                break;
            }
            line.clear();
        }
        let _ = child.kill();
        let status = child.wait().unwrap();
        assert!(
            verified,
            "guest did not verify persistent data before interruption: {line:?} {status}"
        );
    }
}

#[test]
fn library_launches_a_second_wii_title_with_the_first_titles_open_save() {
    use storage_program::*;

    let root = Scratch::new();
    let storage = root.path().join("storage");
    let cli = || {
        let mut command = common::alchemii();
        command.current_dir(root.path());
        command
    };

    let input = root.path().join("first");
    let mut source = new_code();
    open(&mut source, b"/dev/fs\0");
    let mut attr = [0; 0x4a];
    attr[6..12].copy_from_slice(b"/save\0");
    bytes(&mut source, ATTR, &attr);
    request(&mut source, 6, 0, [9, ATTR, 0x4a, 0, 0]);
    open(&mut source, b"/save\0");
    bytes(&mut source, DATA, b"save");
    request(&mut source, 4, 1, [DATA, 4, 0, 0, 0]);
    // Leave the file open. The switch itself must flush it.
    launch(&mut source, 0x0001_0000_5050_5342);
    make_wii(&input, &source, None);

    let second = root.path().join("second");
    let mut destination = new_code();
    open(&mut destination, b"/save\0");
    let mut fail = vec![compare(&mut destination, 8, 0)];
    request(&mut destination, 3, 0, [DATA, 4, 0, 0, 0]);
    fail.push(compare(&mut destination, 8, 4));
    destination.push(d(32, 9, 4, (DATA - BLOCK) as i32));
    fail.push(compare(&mut destination, 9, u32::from_be_bytes(*b"save")));
    load_word(&mut destination, 10, 0x8000_0000);
    for (op, address) in [(34, 0x3186), (32, 0x318c), (32, 0x3190)] {
        destination.push(d(op, 9, 10, address));
        fail.push(compare(&mut destination, 9, 0));
    }
    bytes(&mut destination, DATA, b"okay");
    let skip_failure = destination.len();
    destination.push(0);
    let failed = destination.len();
    bytes(&mut destination, DATA, b"fail");
    let stop = destination.len();
    destination[skip_failure] = common::branch(skip_failure, stop, false);
    for at in fail {
        branch(&mut destination, at, failed);
    }
    open(&mut destination, b"/dev/stm/immediate\0");
    request(&mut destination, 6, 1, [0x2003, DATA, 4, 0, 0]);
    destination.push(0x4800_0000);
    make_wii(&second, &destination, None);

    let input = input.join("extracted");
    let second = second.join("extracted");
    for (path, id) in [(&input, b"PPSA00"), (&second, b"PPSB00")] {
        let header = path.join("sys/boot.bin");
        let mut boot = fs::read(&header).unwrap();
        boot[..6].copy_from_slice(id);
        fs::write(header, boot).unwrap();
    }
    let first_build = root.path().join("build-first");
    let second_build = root.path().join("build-second");
    for (path, out) in [(&input, &first_build), (&second, &second_build)] {
        checked(
            cli()
                .arg("build")
                .arg(path)
                .args(["--no-translate", "--register", "--out"])
                .arg(out)
                .arg("--storage")
                .arg(&storage)
                .output()
                .unwrap(),
        );
    }

    let list = || {
        checked(
            cli()
                .arg("library")
                .arg("--storage")
                .arg(&storage)
                .output()
                .unwrap(),
        )
    };
    let before = list();
    assert!(before.contains("PPSA00") && before.contains("PPSB00"));
    let output = checked(
        cli()
            .arg("run")
            .arg(&input)
            .arg("--no-translate")
            .arg("--out")
            .arg(&first_build)
            .args(["--", "--storage"])
            .arg(&storage)
            .args(["--max-cycles", "300000000"])
            .output()
            .unwrap(),
    );
    assert!(output.contains("launch=0001000050505342"), "{output}");
    assert!(
        output.contains("action=Shutdown argument=0x6f6b6179"),
        "{output}"
    );

    // The same titles as game libraries (spec 01b): the first hands over, the second reads its save.
    if cfg!(all(unix, feature = "window")) {
        fs::remove_file(storage.join("n2f73617665")).unwrap();
        for (path, out) in [(&input, &first_build), (&second, &second_build)] {
            checked(
                cli()
                    .arg("build")
                    .arg(path)
                    .args(["--desktop", "--play", "--split", "--register", "--out"])
                    .arg(out)
                    .arg("--storage")
                    .arg(&storage)
                    .output()
                    .unwrap(),
            );
        }
        let handover = root.path().join("handover.json");
        let play = |build: &Path, disc: &Path| {
            cli()
                .arg("play")
                .arg(build.join(format!(
                    "play-v2/alchemii-game{}",
                    std::env::consts::DLL_SUFFIX
                )))
                .arg(disc)
                .args(["--play", "--headless", "--max-cycles", "300000000"])
                .arg("--storage")
                .arg(&storage)
                .arg("--handover")
                .arg(&handover)
                .output()
                .unwrap()
        };
        let status = play(&first_build, &input).status.code();
        assert_eq!(
            status,
            Some(alchemii_runtime::desktop::HANDOVER_STATUS.into())
        );
        let record: Value = serde_json::from_slice(&fs::read(&handover).unwrap()).unwrap();
        assert_eq!(record["title"], 0x0001_0000_5050_5342_u64);
        let output = checked(play(&second_build, &second));
        assert!(
            output.contains("action=Shutdown argument=0x6f6b6179"),
            "{output}"
        );
        // The Play builds have their own keys, and the list below is about the first two.
        for (code, build) in [("PPSA00", &first_build), ("PPSB00", &second_build)] {
            let key = list()
                .lines()
                .find(|line| line.contains(code) && line.contains("+play-v2"))
                .and_then(|line| line.split_whitespace().next().map(str::to_owned))
                .unwrap_or_else(|| panic!("{} is not registered", build.display()));
            checked(
                cli()
                    .args(["library", "remove", &key, "--storage"])
                    .arg(&storage)
                    .output()
                    .unwrap(),
            );
        }
    }

    fs::rename(first_build.join("alchemii-game"), first_build.join("moved")).unwrap();
    assert!(
        list()
            .lines()
            .any(|line| line.contains("PPSA00") && line.contains("build output missing"))
    );
    checked(
        cli()
            .args(["library", "remove", "PPSB00", "--storage"])
            .arg(&storage)
            .output()
            .unwrap(),
    );
    assert!(!list().contains("PPSB00"));
    assert!(storage.join("n2f73617665").is_file());
}

#[test]
#[ignore = "writes an extracted Wii fixture for desktop smoke checks"]
fn write_wii_desktop_fixture() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/local/integration/desktop-wii");
    make_wii_display(&root);
}

fn make_wii_display(root: &Path) {
    let mut code = Vec::new();
    load_word(&mut code, 7, 0xcc00_2000);
    for (offset, value) in [
        (4, 429),
        (0x0c, 3 << 16 | 24),
        (0x10, 2 << 16 | 25),
        (0x1c, 0x0010_0000),
        (0x24, 0x0010_0000),
        (0x48, 0x2828_0000),
        (0, (240 << 4 | 6) << 16 | 3),
    ] {
        load_word(&mut code, 3, value);
        code.push(d(36, 3, 7, offset));
    }
    code.push(0x4800_0000); // b .
    make_wii(root, &code, None);
}

#[test]
#[ignore = "requires offline wasm32 tooling and Chromium"]
fn browser_live_pointer_calibration_and_storage_transfer() {
    use std::io::{BufRead as _, BufReader};
    use std::process::Stdio;

    let cli = || common::alchemii();
    let scratch = Scratch::new();
    let root = scratch.path();
    make_wii_display(root);
    let disc = root.join("extracted");
    let site = root.join("site");
    let library = root.join("library");
    checked(
        cli()
            .arg("build")
            .arg(&disc)
            .args(["--target", "web", "--play", "--site"])
            .arg(&site)
            .env("ALCHEMII_WEB_SHELL", "off")
            .arg("--storage")
            .arg(&library)
            .output()
            .unwrap(),
    );
    let mut server = cli()
        .arg("serve")
        .arg(&site)
        .args(["--port", "0", "--storage"])
        .arg(&library)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut url = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut url)
        .unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/web/served-disc-check.mjs");
    let result = Command::new("node")
        .arg(script)
        .args(["calibration", url.trim()])
        .arg(&site)
        .arg(&disc)
        .output();
    let _ = server.kill();
    let _ = server.wait();
    print!("{}", checked(result.unwrap()));
}

/// Loads and stores in both banks of the Wii: every width, sign-extending, byte-reversed,
/// unaligned and update forms through MEM1, MEM2 and both uncached mirrors, then reads of
/// each bank through its other mirror, the last word of MEM1, the word the loader put in
/// MEM2, and the MEM1 word at the MEM2 stores' offset, which a store to the wrong bank would
/// change. LR ends as the checksum.
///
/// With `split` each access ends a block, so none joins a hoisted group; without it adjacent
/// accesses do, and each base also gets a run of loads. Returns the code and the indices of
/// the call and of the called body.
fn both_banks_code(split: bool) -> (Vec<u32>, usize, usize) {
    const RLWINM_R3_5: u32 = (21 << 26) | (3 << 21) | (3 << 16) | (5 << 11) | (31 << 1);
    let fold = |code: &mut Vec<u32>, register: u32| {
        code.extend([RLWINM_R3_5, x(3, 3, register, 266, false)]); // r3 = rotl(r3, 5) + r
    };
    // `b .+4` after each access ends its block.
    const NEXT: u32 = 0x4800_0004;
    let mut body = vec![d(14, 3, 0, 0)];
    // r4 MEM1, r6 MEM2, r7 uncached MEM2, r8 uncached MEM1: r7 and r8 alias r6 and r4.
    for (base, address) in [
        (4, 0x8000_6000),
        (6, 0x9000_5000),
        (7, 0xd000_5000),
        (8, 0xc000_6000),
    ] {
        load_word(&mut body, base, address);
        load_word(&mut body, 11, 0xa1b2_c3d4 ^ (address >> 12));
        body.push(d(14, 14, base, 16)); // addi r14, base, 16
        for store in [
            d(36, 11, base, 0),       // stw r11, 0(base)
            d(38, 11, base, 5),       // stb r11, 5(base)
            d(44, 11, base, 10),      // sth r11, 10(base)
            x(11, 0, 14, 662, false), // stwbrx r11, 0, r14
        ] {
            body.extend([store, NEXT]);
        }
        for load in [
            d(32, 5, base, 0),       // lwz
            d(34, 5, base, 5),       // lbz
            d(40, 5, base, 10),      // lhz
            d(42, 5, base, 10),      // lha
            d(32, 5, base, 3),       // lwz, unaligned
            x(5, 0, 14, 534, false), // lwbrx r5, 0, r14
            d(32, 5, base, 16),      // lwz
        ] {
            body.extend([load, NEXT]);
            fold(&mut body, 5);
        }
        body.extend([d(14, 15, base, 0), d(33, 5, 15, 8), NEXT]); // lwzu r5, 8(r15)
        fold(&mut body, 5);
        fold(&mut body, 15);
        if !split {
            // lwz r5, 0; lhz r16, 10; lwz r17, 16; lbz r18, 5
            body.extend([
                d(32, 5, base, 0),
                d(40, 16, base, 10),
                d(32, 17, base, 16),
                d(34, 18, base, 5),
            ]);
            for register in [5, 16, 17, 18] {
                fold(&mut body, register);
            }
        }
    }
    // Each bank through the other mirror: the uncached stores came last.
    for (base, offset) in [(6, 0), (4, 0), (7, 16), (8, 16)] {
        body.extend([d(32, 5, base, offset), NEXT]);
        fold(&mut body, 5);
    }
    load_word(&mut body, 9, 0x817f_fffc);
    body.extend([d(36, 11, 9, 0), NEXT, d(32, 5, 9, 0), NEXT]); // the last word of MEM1
    fold(&mut body, 5);
    // The loader's word in MEM2, and MEM1 at the MEM2 stores' offset.
    for address in [0x9000_4000, 0x8000_5000, 0x8000_5004, 0x8000_5010] {
        load_word(&mut body, 9, address);
        body.extend([d(32, 5, 9, 0), NEXT]);
        fold(&mut body, 5);
    }
    body.push(0x4e80_0020); // blr
    if !split {
        body.retain(|&word| word != NEXT);
    }

    let mut code = Vec::new();
    let call = code.len();
    code.push(0); // patched: bl body
    // Stop-PC mode (--guest-result) bypasses Play direct functions, so publish
    // the checksum in LR and park instead.
    code.push(0x7c68_03a6); // mtlr r3
    code.push(0x4800_0000); // b .
    let start = code.len();
    code.extend(body);
    code[call] = 0x4800_0001 | ((start - call) as u32 * 4);
    (code, call, start)
}

/// Build `disc` into `root/name` with a library of its own. Returns the game's directory and
/// the build's log.
fn build_both_banks(
    root: &Path,
    disc: &Path,
    name: &str,
    args: &[&str],
) -> (std::path::PathBuf, String) {
    let out = root.join(name);
    let output = common::alchemii()
        .arg("build")
        .arg(disc)
        .arg("--out")
        .arg(&out)
        .arg("--storage")
        .arg(out.with_extension("library"))
        .args(args)
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stderr).into_owned();
    checked(output);
    let dir = if args.is_empty() {
        out
    } else {
        out.join("play-v2")
    };
    (dir, log)
}

/// Run a game of `build_both_banks` until it parks and return its checksum.
fn run_both_banks(dir: &Path, disc: &Path, play: bool, learn: bool) -> u64 {
    let report = dir.join("report.json");
    let mut game = Command::new(dir.join("alchemii-game"));
    game.current_dir(dir)
        .arg(disc)
        .args(["--headless", "--max-cycles", "400000", "--report"])
        .arg(&report);
    if play {
        game.arg("--play");
    }
    if learn {
        game.arg("--learn-entries");
    }
    checked(game.output().unwrap());
    read_report(&report)["lr"].as_u64().unwrap()
}

/// Play v2 hoisted groups on the Wii test each base's span in MEM1 and then in MEM2 and join
/// one copy of the accesses. The checksum must equal the exact build's.
#[test]
fn play_v2_wii_groups_match_exact_in_both_banks() {
    let (code, _, _) = both_banks_code(false);
    let root = Scratch::new();
    make_wii(root.path(), &code, None);
    let disc = root.path().join("extracted");
    let (exact_dir, _) = build_both_banks(root.path(), &disc, "exact", &[]);
    let exact = run_both_banks(&exact_dir, &disc, false, false);
    assert_ne!(exact, 0);
    let (play_dir, _) = build_both_banks(root.path(), &disc, "play", &["--play"]);
    let ir = common::module_text(&play_dir, "shard000");
    assert!(ir.contains("hg_test_two"), "no group tested both banks");
    assert_eq!(
        run_both_banks(&play_dir, &disc, true, false),
        exact,
        "Play v2 differed from Exact"
    );
}

/// Play v2 single loads and stores on the Wii test MEM1 and then MEM2 and join one copy of
/// the access. The checksum must equal the exact build's.
#[test]
fn play_v2_wii_loads_and_stores_match_exact_in_both_banks() {
    let (code, call, start) = both_banks_code(true);
    let root = Scratch::new();
    make_wii(root.path(), &code, None);
    let disc = root.path().join("extracted");
    // Spec 05c §8 item 2: exact, then Play v2 under each tier policy. The full build's run
    // records the profile the `profile` builds start from.
    let build = |name: &str, args: &[&str]| build_both_banks(root.path(), &disc, name, args);
    let run = |dir: &Path, play, learn| run_both_banks(dir, &disc, play, learn);
    let (exact_dir, _) = build("exact", &[]);
    let exact = run(&exact_dir, false, false);
    assert_ne!(exact, 0);

    let (play_dir, _) = build("play", &["--play"]);
    let ir = common::module_text(&play_dir, "shard000");
    assert!(
        ir.contains("pbank_join"),
        "the stores did not join both banks"
    );
    assert_eq!(
        run(&play_dir, true, true),
        exact,
        "Play v2 differed from Exact"
    );

    let (compact_dir, _) = build("compact", &["--play", "--play-tiers", "compact"]);
    let helpers = common::module_text(&compact_dir, "play_compact");
    assert!(
        helpers.contains("pbank_join"),
        "the compact stores did not join both banks"
    );
    assert_eq!(
        run(&compact_dir, true, false),
        exact,
        "compact Play v2 differed from Exact"
    );

    // The recorded samples name the text section; the profiles name either the accessing
    // function's first instruction or only the parking loop.
    let recorded: Vec<Value> =
        serde_json::from_slice(&fs::read(play_dir.join(".cache/sampled-offsets.json")).unwrap())
            .unwrap();
    let park = 4 * (call as u64 + 2);
    let template = recorded
        .iter()
        .find(|entry| entry["offset"] == park)
        .unwrap_or_else(|| panic!("no sample in the parking loop: {recorded:?}"))
        .clone();
    for (name, offset, body_tier) in [
        ("profile-body", 4 * start as u64, "full"),
        ("profile-park", park, "compact"),
    ] {
        let mut entry = template.clone();
        entry["offset"] = offset.into();
        let profile = root.path().join(format!("{name}.json"));
        fs::write(&profile, serde_json::to_vec(&vec![entry]).unwrap()).unwrap();
        let (dir, log) = build(
            name,
            &[
                "--play",
                "--play-tiers",
                "profile",
                "--play-profile",
                profile.to_str().unwrap(),
            ],
        );
        assert!(
            log.contains("play tiers: policy profile;")
                && log.contains("profile entries 1 used, 0 ignored"),
            "{log}"
        );
        let shard = common::module_text(&dir, "shard000");
        // The accessing function is the one that ends in `blr` after its loads; its tier
        // shows in whether its loads call the shared helpers.
        let body_compact = shard.contains("call i32 @play_compact_lgpr4(");
        assert_eq!(
            body_compact,
            body_tier == "compact",
            "{name}: the accessing function is not {body_tier}"
        );
        assert_eq!(
            run(&dir, true, false),
            exact,
            "{name}: Play v2 differed from Exact"
        );
    }
}

fn build_psq_site(root: &Path, mode: &str) -> std::path::PathBuf {
    let out = root.join(mode);
    let target_dir = Path::new(env!("CARGO_BIN_EXE_alchemii"))
        .parent()
        .expect("binary directory")
        .join("direct-wasm-games");
    let mut cmd = common::alchemii();
    cmd.arg("build")
        .arg(root.join("extracted"))
        .args(["--target", "web", "--out"])
        .arg(&out)
        .arg("--storage")
        .arg(root.join("library"))
        .env("CARGO_TARGET_DIR", target_dir);
    let site = if mode == "play" {
        cmd.args(["--play", "--play-tiers", "full"]);
        out.join("play-v2")
    } else {
        out
    };
    checked(cmd.output().unwrap());
    site
}

#[test]
fn wasm_play_quantized_float_stores_reach_both_wii_banks() {
    let root = Scratch::new();
    let root = root.path();
    let disc = root.join("extracted");
    let mut code = Vec::new();
    load_word(&mut code, 5, alchemii_ppc::HID2_PSE);
    code.extend([
        common::mtspr(5, 920),
        0x7c00_00a6,
        d(24, 0, 0, 0x2000),
        0x7c00_0124,
    ]);
    code.extend([0x4800_000d, d(14, 1, 0, 42), 0x4800_0000]); // bl body, publish success, park
    load_word(&mut code, 4, 0x8000_6000);
    for (offset, word) in [(0, 0x3fa0_0000), (4, 0xc060_0000)] {
        load_word(&mut code, 5, word);
        code.push(d(36, 5, 4, offset));
    }
    code.extend([d(14, 0, 0, 0), d(14, 7, 0, 8)]);
    for base in [0x8000_7000, 0x9000_7000] {
        load_word(&mut code, 6, base);
        code.extend([
            d(56, 2, 4, 0),                    // psq_l f2, 0(r4)
            d(61, 2, 6, 8),                    // psq_stu f2, 8(r6)
            d(4, 3, 6, 6 << 1),                // psq_lx f3, r6, r0
            d(4, 3, 6, (7 << 11) | (39 << 1)), // psq_stux f3, r6, r7
            d(60, 2, 6, 0x8008),               // psq_st f2, 8(r6), W=1
        ]);
        load_word(&mut code, 9, base + 16);
        code.extend([x(0, 6, 9, 0, false), 0x4082_0000]);
        for (offset, word) in [
            (-8, 0x3fa0_0000),
            (-4, 0xc060_0000),
            (0, 0x3fa0_0000),
            (4, 0xc060_0000),
            (8, 0x3fa0_0000),
            (12, 0),
        ] {
            load_word(&mut code, 9, word);
            code.extend([d(32, 8, 6, offset), x(0, 8, 9, 0, false), 0x4082_0000]);
        }
    }
    code.push(0x4e80_0020);
    make_wii(root, &code, None);
    for name in ["exact", "play"] {
        let site = build_psq_site(root, name);
        let config = root.join("config.json");
        fs::write(&config, json!({"play":name=="play"}).to_string()).unwrap();
        checked(
            Command::new("node")
                .arg(site.join("node-check.mjs"))
                .arg(&disc)
                .arg(root.join("result"))
                .args(["--cycles", "10000", "--config"])
                .arg(&config)
                .output()
                .unwrap(),
        );
        let report: Value =
            serde_json::from_slice(&fs::read(root.join("result-report.json")).unwrap()).unwrap();
        assert!(
            report["translated"].as_u64().unwrap() > 0,
            "{name}: {report}"
        );
        assert_eq!(report["sp"], 42, "{name}: {report}");
    }
}

#[allow(dead_code)]
#[path = "../../runtime/tests/graphics/guest.rs"]
mod guest;

// A four-pixel XFB is exactly one paired store. The hook invalidates it
// completely. A sixteen-pixel XFB retains the other bytes until lwarx resolves
// the tail. A missed hook both adds a readback and overwrites the stored lanes.
fn watched_psq_program() -> (Vec<u32>, Vec<u32>) {
    use alchemii_runtime::hw::{CP, FIFO, PE, PI};
    let mut code = Vec::new();
    let mut reads = vec![];
    let mut store = |base, offset, word, half| {
        load_word(&mut code, 4, base | 0xc000_0000);
        load_word(&mut code, 5, word);
        code.push(d(if half { 44 } else { 36 }, 5, 4, offset));
    };
    for (offset, word) in [(12, 0x8000), (16, 0x8fe0), (20, 0x8000)] {
        store(PI, offset, word, false);
    }
    for (offset, word) in [
        (0x20, 0x8000u32),
        (0x24, 0x8fe0),
        (0x34, 0x8000),
        (0x38, 0x8000),
    ] {
        store(CP, offset, word.rotate_left(16), false);
    }
    store(CP, 2, 0x11, true);
    store(PE, 8, 2, true);
    store(0x7000, 0, 0x3fa0_0000, false);
    store(0x7000, 4, 0xc060_0000, false);
    load_word(&mut code, 5, alchemii_ppc::HID2_PSE);
    code.extend([
        common::mtspr(5, 920),
        0x7c00_00a6,
        d(24, 0, 0, 0x2000),
        0x7c00_0124,
    ]);
    load_word(&mut code, 7, 0x8000_7000);
    let mut calls = Vec::new();
    for bank in [0, 0x1000_0000] {
        for update in [false, true] {
            for width in [4, 16] {
                let dest = bank + 0xa000 + calls.len() as u32 * 0x100;
                let mut commands = Vec::new();
                guest::bp_commands(
                    &mut commands,
                    &[
                        (0x4b, dest >> 5),
                        (0x4a, width - 1),
                        (0x4d, 1),
                        (0x53, guest::FILTER_CENTER),
                        (0x52, 1 << 14),
                    ],
                );
                load_word(&mut code, 4, FIFO | 0xc000_0000);
                for word in guest::fifo_words(&commands) {
                    load_word(&mut code, 5, word);
                    code.push(d(36, 5, 4, 0));
                }
                if width == 16 {
                    reads.push(dest);
                }
                load_word(
                    &mut code,
                    6,
                    0x8000_0000 + dest - if update { 8 } else { 0 },
                );
                code.extend([d(14, 8, 0, 2), common::mtspr(8, 9)]);
                calls.push((code.len(), update));
                code.push(0);
                load_word(&mut code, 9, 0x8000_0000 + dest);
                code.extend([
                    x(0, 6, 9, 0, false),
                    0x4082_0000,
                    d(14, 8, 0, 8),         // li r8, 8
                    x(31, 6, 8, 20, false), // lwarx r31, r6, r8 (resolves 16-px tail)
                    x(29, 0, 6, 20, false), // lwarx r29, 0, r6 (resolves missed 4-px copy)
                    x(0, 0, 7, 150, true),  // stwcx. r0, 0, r7 (clear reservation for fast stores)
                    d(32, 30, 6, 4),        // lwz r30, 4(r6)
                ]);
                for (r, bits) in [(29, 0x4020_0000), (30, 0xc0e0_0000)] {
                    load_word(&mut code, 9, bits);
                    code.extend([x(0, r, 9, 0, false), 0x4082_0000]);
                }
            }
        }
    }
    code.extend([d(14, 1, 0, 42), 0x4800_0000]);
    for update in [false, true] {
        let head = code.len();
        for &(at, u) in &calls {
            if u == update {
                code[at] = common::branch(at, head, true);
            }
        }
        // Two blocks with a real paired operation keep f2 resident. An
        // updating transfer instead uses the ordinary checked store path.
        code.extend([
            d(56, 1, 7, 0),
            d(4, 2, 1, (1 << 11) | (21 << 1)),
            0x4800_0004,
        ]);
        if update {
            code.extend([d(61, 2, 6, 8), 0x4200_0008, 0x4e80_0020, d(14, 6, 6, -8)]);
            code.push(common::branch(code.len(), head, false));
        } else {
            code.extend([d(60, 2, 6, 0), 0x4200_fff0, 0x4e80_0020]);
        }
    }
    (code, reads)
}

#[test]
fn wasm_play_psq_stores_invalidate_watched_lines_in_both_banks() {
    let temp = Scratch::new();
    let root = temp.path();
    let disc = root.join("extracted");
    let (code, reads) = watched_psq_program();
    make_wii(root, &code, None);
    let mut exact: Option<Value> = None;
    for mode in ["exact", "play"] {
        let site = build_psq_site(root, mode);
        let result = checked(
            Command::new("node")
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/web/psq-copies.mjs"))
                .arg(site)
                .arg(&disc)
                .arg(mode)
                .output()
                .unwrap(),
        );
        let result: Value = serde_json::from_str(&result).unwrap();
        let report = &result["report"];
        assert_eq!(result["reads"], json!(reads), "{mode}: {result}");
        assert_eq!(report["sp"], 42, "{mode}: {result}");
        assert!(report["translated"].as_u64().unwrap() > 0);
        if let Some(ref reference) = exact {
            for field in [
                "pc",
                "lr",
                "sp",
                "msr",
                "cycles",
                "exceptions",
                "exception_counts",
            ] {
                assert_eq!(report[field], reference[field], "{field}");
            }
        } else {
            exact = Some(report.clone());
        }
    }
}

// The same pending-copy script with a real renderer and the native LLVM
// store path. This also pins the count used by the Node sink.
#[test]
#[ignore = "requires a GPU adapter"]
fn native_play_psq_stores_invalidate_watched_lines_in_both_banks() {
    let temp = Scratch::new();
    let root = temp.path();
    let disc = root.join("extracted");
    let (code, reads) = watched_psq_program();
    make_wii(root, &code, None);
    let out = root.join("native");
    checked(
        common::alchemii()
            .arg("build")
            .arg(&disc)
            .args(["--gpu", "--play", "--play-tiers", "full", "--out"])
            .arg(&out)
            .arg("--storage")
            .arg(root.join("library"))
            .output()
            .unwrap(),
    );
    let dir = out.join("play-v2");
    let output = Command::new(dir.join("alchemii-game"))
        .current_dir(&dir)
        .arg(&disc)
        .args([
            "--headless",
            "--renderer",
            "gpu",
            "--play",
            "--max-cycles",
            "100000",
            "--report",
            "report.json",
            "--stats",
        ])
        .output()
        .unwrap();
    let stats = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stats}");
    let count = stats
        .split_whitespace()
        .find_map(|s| s.strip_prefix("gpu_copy_reads="))
        .and_then(|s| s.parse::<usize>().ok());
    assert_eq!(count, Some(reads.len()), "{stats}");
    let report: Value =
        serde_json::from_slice(&fs::read(dir.join("report.json")).unwrap()).unwrap();
    assert_eq!(report["sp"], 42, "{report}");
}
