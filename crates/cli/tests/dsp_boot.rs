#![cfg_attr(test, allow(clippy::unwrap_used))]

#[allow(dead_code)]
mod common;

use common::{Scratch, d, fixture_with_data_address, load_word, mtspr, x};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, process::Command};

const DATA: u32 = 0x8000_5000;
const PHYSICAL_DATA: u32 = DATA & 0x7fff_ffff;
const UPLOAD: u32 = PHYSICAL_DATA + 0x80;
const DSP_START: u16 = 0x123;

fn dsp_program(samples: [[i16; 2]; 8]) -> Vec<u8> {
    let mut code = Vec::new();
    // Read a CPU mail, return its low half and then perform an exact 4-byte
    // round trip through DSP data RAM using an intentionally unrounded DSBL.
    code.extend([0x00d8_u16, 0xffff]);
    code.extend([0x16fc, 0x2468, 0x00f8, 0xfffd]);
    for (address, value) in [
        (0xc9, 0),
        (0xcd, 0x20),
        (0xce, 0x8000),
        (0xcf, PHYSICAL_DATA as u16 + 0x40),
        (0xcb, 3),
        (0xc9, 1),
        (0xcf, PHYSICAL_DATA as u16 + 0x60),
        (0xcb, 3),
    ] {
        code.extend([0x1600 | address, value]);
    }
    // Generate the signed stereo samples with the accelerator and store its
    // output directly in DSP data RAM for the audio DMA block.
    code.extend([0x16d1, 0x0016, 0x16de, 2]);
    for (offset, sample) in samples.into_iter().flatten().enumerate() {
        code.extend([
            0x16df,
            (sample / 4) as u16,
            0x00de,
            0xffdd,
            0x0200,
            (sample / 2) as u16,
            0x00fe,
            offset as u16,
        ]);
    }
    code.extend([
        0x16cd,
        0,
        0x16cf,
        PHYSICAL_DATA as u16 + 0x20,
        0x16cb,
        31,
        0x16fb,
        1,
        0x0021,
    ]);

    // Wait for CMBH.M, including when the CPU has not yet sent a mail.
    let mut wait = vec![0x00de, 0xfffe, 0x02c0, 0x8000, 0x029c, DSP_START];
    wait.extend(code);
    wait.into_iter().flat_map(u16::to_be_bytes).collect()
}

fn write_half(code: &mut Vec<u32>, offset: i32, value: u32) {
    load_word(code, 5, value);
    code.push(d(44, 5, 4, offset));
}

fn write_word(code: &mut Vec<u32>, offset: i32, value: u32) {
    load_word(code, 5, value);
    code.push(d(36, 5, 4, offset));
}

fn wait_bit(code: &mut Vec<u32>, offset: i32, mask: i32, set: bool) {
    code.extend([
        d(40, 5, 4, offset),                         // lhz
        d(28, 5, 5, mask),                           // andi.
        if set { 0x4182_fff8 } else { 0x4082_fff8 }, // beq/bne to lhz
    ]);
}

fn check_word(code: &mut Vec<u32>, offset: i32, value: u32, failures: &mut Vec<usize>) {
    code.push(d(32, 6, 4, offset));
    load_word(code, 5, value);
    code.push(x(0, 6, 5, 0, false)); // cmpw
    failures.push(code.len());
    code.push(0);
}

fn program(upload_length: usize) -> Vec<u32> {
    let mut code = Vec::new();
    let mut failures = Vec::new();
    load_word(&mut code, 4, 0xcc00_5000);

    write_half(&mut code, 0x0a, 0x08ac);
    write_half(&mut code, 0x0a, 0x08ad);
    wait_bit(&mut code, 0x0a, 1, false);
    code.push(d(32, 5, 4, 4)); // drain mailbox
    for _ in 0..2 {
        write_word(&mut code, 0x20, PHYSICAL_DATA);
        write_word(&mut code, 0x24, 0);
        write_word(&mut code, 0x28, 32);
        wait_bit(&mut code, 0x0a, 0x20, true);
        write_half(&mut code, 0x0a, 0x0824);
    }
    write_half(&mut code, 0x0a, 4);
    wait_bit(&mut code, 0x0a, 0x400, false);
    write_half(&mut code, 0x0a, 0);
    wait_bit(&mut code, 4, 0x8000, true);
    check_word(&mut code, 4, 0x8054_4348, &mut failures);
    write_half(&mut code, 0x0a, 4);
    write_half(&mut code, 0x0a, 0x805);
    wait_bit(&mut code, 0x0a, 1, false);

    write_half(&mut code, 0x0a, 0x800);
    wait_bit(&mut code, 4, 0x8000, true);
    check_word(&mut code, 4, 0x8071_feed, &mut failures);
    for (command, value) in [
        (0x1234_5678, 1),
        (0x1234_5678, 2),
        (0x80f3_a001, UPLOAD),
        (0x80f3_a002, upload_length as u32),
        (0x80f3_b002, 0x1111),
        (0x80f3_c002, u32::from(DSP_START)),
        (0x80f3_d001, u32::from(DSP_START)),
    ] {
        for mail in [command, value] {
            write_word(&mut code, 0, mail);
            wait_bit(&mut code, 0, 0x8000, false);
        }
    }

    write_word(&mut code, 0, 0x1357_55aa);
    wait_bit(&mut code, 4, 0x8000, true);
    check_word(&mut code, 4, 0xa468_55aa, &mut failures);
    wait_bit(&mut code, 0x0a, 0x80, true);
    load_word(&mut code, 4, DATA);
    check_word(&mut code, 0x60, 0x89ab_cdef, &mut failures);
    load_word(&mut code, 4, 0xcc00_5000);
    write_word(&mut code, 0x30, PHYSICAL_DATA + 32);
    write_half(&mut code, 0x36, 0x8001);
    wait_bit(&mut code, 0x0a, 8, true);
    write_half(&mut code, 0x0a, 0x80c); // keep DSP halted, clear first reload IRQ
    load_word(&mut code, 6, 0xcc00_6c00);
    code.extend([d(14, 5, 0, 64), d(36, 5, 6, 0)]); // 32 kHz after first block
    wait_bit(&mut code, 0x0a, 8, true);
    write_half(&mut code, 0x36, 0);
    code.extend([d(14, 5, 0, 300), mtspr(5, 9), 0x4200_0000]); // wait for stop
    check_word(&mut code, 0x38, 0, &mut failures);
    code.extend([d(14, 3, 0, 42), 0x4400_0002]);

    let failure = code.len();
    code.extend([d(14, 3, 0, 0), 0x4400_0002]);
    for index in failures {
        code[index] = 0x4082_0000 | (((failure - index) as u32 * 4) & 0xfffc);
    }
    code
}

#[test]
fn dsp_startup_loader_report_and_audio_capture_match_in_both_paths() {
    let root = Scratch::new();
    let path = root.path();
    let samples: [[i16; 2]; 8] =
        std::array::from_fn(|i| if i < 4 { [600, -400] } else { [-600, 400] });
    let upload = dsp_program(samples);
    let digest: String = Sha256::digest(&upload)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut data = vec![0; 0x80];
    data[0x40..0x44].copy_from_slice(&0x89ab_cdef_u32.to_be_bytes());
    data.extend(&upload);
    fixture_with_data_address(path, &program(upload.len()), &data, DATA);
    let disc = path.join("extracted");
    let out = path.join("out");
    let config = path.join("config.json");
    fs::write(&config, br#"{"core_hz":1000000}"#).unwrap();
    let build = Command::new(env!("CARGO_BIN_EXE_alchemii"))
        .arg("build")
        .arg(&disc)
        .arg("--out")
        .arg(&out)
        .arg("--storage")
        .arg(out.with_extension("library"))
        .arg("--config")
        .arg(&config)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );

    let run = |fallback, fast: Option<&str>| {
        let report = path.join("report.json");
        let audio = path.join("audio.json");
        let mut command = Command::new(out.join("alchemii-game"));
        command
            .arg(&disc)
            .args(["--guest-result", "--max-cycles", "4000", "--report"])
            .arg(&report)
            .arg("--audio")
            .arg(&audio);
        if fallback {
            command.arg("--fallback");
        }
        if let Some(fast) = fast {
            command.arg(fast);
            if fast == "--fast=dsp" {
                command.args(["--fast-dsp-quantum", "0.240", "--stats"]);
            }
        }
        let output = command.output().unwrap();
        let log = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success(),
            "{log} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(log.contains("result=42 "), "{log}");
        assert_eq!(
            log.matches("DSP unknown loader command 0x12345678").count(),
            1
        );
        assert_eq!(
            log.matches(&format!("DSP upload length={} ", upload.len()))
                .count(),
            1
        );
        let mut report: Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        assert_eq!(report["translated"].as_u64() == Some(0), fallback);
        let combined = fast == Some("--fast=depth,idle,audio");
        if combined || fast == Some("--fast=audio") {
            assert_eq!(report["fast"]["audio"], true);
            assert_eq!(report["fast"]["depth"], combined);
            assert_eq!(report["fast"]["idle"], combined);
            assert_eq!(report["fast"]["dsp"], false);
            assert_eq!(
                report["dsp_audio_hle"],
                json!({"native_frames": 0, "interpreted_frames": 16}),
            );
            let upload = report["dsp_uploads"][0].as_object_mut().unwrap();
            let selection = upload.remove("audio_hle").unwrap();
            let cycle = selection["fallback_cycle"].as_u64().unwrap();
            assert!(cycle > 0 && cycle < report["cycles"].as_u64().unwrap());
            assert_eq!(
                selection,
                json!({
                    "profile": null,
                    "mode": "interpreted",
                    "fallback_reason": "unrecognized_upload",
                    "fallback_cycle": cycle,
                }),
            );
            let report_fields = report.as_object_mut().unwrap();
            report_fields.remove("dsp_audio_hle");
            if combined {
                report_fields
                    .get_mut("fast")
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .remove("audio");
            } else {
                report_fields.remove("fast");
                report_fields.remove("audio_underruns");
            }
        }
        match fast {
            Some("--fast=dsp") => {
                assert_eq!(report["fast"]["dsp"], true);
                assert!(
                    String::from_utf8_lossy(&output.stderr)
                        .contains("dsp_dry_runs=0 dsp_dry_steps=0")
                );
            }
            Some("--fast" | "--fast=depth,idle,audio") => {
                assert_eq!(report["fast"]["dsp"], false);
                assert_eq!(report["fast"]["depth"], true);
                assert_eq!(report["fast"]["idle"], true);
                assert!(report["fast"].get("audio").is_none());
                assert!(report.get("dsp_audio_hle").is_none());
            }
            _ => assert!(report.get("fast").is_none()),
        }
        assert_eq!(report["dsp_unknown_loader_commands"], json!([0x12345678]));
        assert_eq!(
            report["dsp_uploads"],
            json!([{
                "length": upload.len(),
                "sha256": digest,
                "destination": DSP_START,
                "start": DSP_START,
            }])
        );
        assert_eq!(report["dsp_execution"]["cpu_mail_taken"], 15);
        assert_eq!(report["dsp_execution"]["dsp_mail_sent"], 3);
        assert_eq!(report["dsp_execution"]["dsp_interrupts_sent"], 1);
        if fallback {
            assert!(report["fallback"].as_u64().unwrap() > 0);
            assert_eq!(report["fallback_by_reason"]["forced"], report["fallback"]);
        }
        for field in ["translated", "fallback", "fallback_by_reason"] {
            report.as_object_mut().unwrap().remove(field);
        }
        let audio: Vec<Value> = serde_json::from_slice(&fs::read(audio).unwrap()).unwrap();
        assert_eq!(audio.len(), 2);
        let first_time = audio[0]["time"].as_u64().unwrap();
        assert_eq!(
            audio,
            [
                json!({"time": first_time, "rate": 48000, "samples": samples}),
                json!({"time": first_time + 167, "rate": 32000, "samples": samples})
            ]
        );
        let mut blocks = Vec::new();
        for (time, rate) in [(first_time, 48_000u32), (first_time + 167, 32_000)] {
            blocks.extend(time.to_be_bytes());
            blocks.extend(rate.to_be_bytes());
            blocks.extend(samples.into_iter().flatten().flat_map(i16::to_be_bytes));
        }
        let audio_digest: String = Sha256::digest(&blocks)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            report["audio_capture"],
            json!({"blocks": 2, "nonzero_blocks": 2, "peak": 600, "sha256": audio_digest})
        );
        (report, audio)
    };
    let exact = run(false, None);
    assert_eq!(exact, run(true, None));
    assert_eq!(exact, run(false, Some("--fast=audio")));
    assert_eq!(exact, run(true, Some("--fast=audio")));
    run(false, Some("--fast=dsp"));
    assert_eq!(
        run(false, Some("--fast")),
        run(false, Some("--fast=depth,idle,audio"))
    );
}
