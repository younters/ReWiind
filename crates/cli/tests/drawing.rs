#![cfg_attr(test, allow(clippy::unwrap_used))]

#[allow(dead_code)]
mod common;
#[path = "../../runtime/tests/graphics/guest.rs"]
mod guest;

use sha2::{Digest, Sha256};
use std::{fs, process::Command};

#[test]
fn drawing_fixture_matches_through_generated_executable_and_fallback() {
    let scratch = common::Scratch::new();
    let path = scratch.path();
    let (code, _) = guest::program();
    let disc = path.join("draw.iso");
    fs::write(
        &disc,
        common::fixture_with_data_address(path, &code, &[], common::DATA).iso,
    )
    .unwrap();
    let out = path.join("out");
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

    let state = path.join("first.ppstate");
    let run = |fallback, coverage| {
        let frames = path.join(match (fallback, coverage) {
            (true, _) => "fallback.json",
            (false, false) => "native.json",
            (false, true) => "coverage.json",
        });
        let report = path.join("report.json");
        let mut run = Command::new(out.join("alchemii-game"));
        run.arg(&disc)
            .args(["--frames", "3", "--result"])
            .arg(&frames)
            .arg("--report")
            .arg(&report);
        if fallback {
            run.arg("--fallback");
        } else if !coverage {
            run.args(["--save-state-at", "1"]).arg(&state);
        }
        if coverage {
            run.arg("--stats");
        }
        let result = run.output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        assert_eq!(report["translated"].as_u64() == Some(0), fallback);
        assert_eq!(report["graphics"]["draws"], 2);
        assert_eq!(report["graphics"]["pixels"], 8);
        let gx = &report["gx_coverage"];
        assert_eq!(gx.is_null(), !coverage);
        if coverage {
            // Every byte stored to the port has a writer, and every draw a producer.
            let classes = gx["by_class"].as_object().unwrap();
            let written: u64 = classes
                .values()
                .map(|class| class["written_bytes"].as_u64().unwrap())
                .sum();
            assert_eq!(Some(written), report["fifo_bytes"].as_u64());
            assert_eq!(gx["share"]["draws"], 2);
            assert_eq!(gx["untraced_blocks"], 0);
            assert_eq!(gx["writer_pc_not_a_store"], 0);
        }
        fs::read(frames).unwrap()
    };
    let native = run(false, false);
    assert_eq!(native, run(true, false));
    assert_eq!(native, run(false, true));
    let frames: Vec<serde_json::Value> = serde_json::from_slice(&native).unwrap();
    let expected = drawing_sha256();
    assert_eq!(frames.len(), 3);
    assert!(frames.iter().all(|frame| frame["sha256"] == expected));

    // The first field ran translated. The restore must honor this run's explicit --fallback.
    let report = path.join("restored.json");
    let result = path.join("resumed.json");
    let restored = Command::new(out.join("alchemii-game"))
        .arg(&disc)
        .args(["--fallback", "--frames", "1", "--load-state"])
        .arg(&state)
        .arg("--report")
        .arg(&report)
        .arg("--result")
        .arg(&result)
        .output()
        .unwrap();
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
    assert!(report["fallback_by_reason"]["forced"].as_u64().unwrap() > 0);
    let resumed: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(result).unwrap()).unwrap();
    assert_eq!(resumed, frames[1..2]);
}

#[test]
fn gpu_headless_records_and_replays_a_generated_game() {
    let scratch = common::Scratch::new();
    let path = scratch.path();
    let (code, _) = guest::program();
    let disc = path.join("draw-gpu.iso");
    let fixture = common::fixture_with_data_address(path, &code, &[], common::DATA).iso;
    let game = std::str::from_utf8(&fixture[..4]).unwrap();
    fs::write(&disc, &fixture).unwrap();
    let out = path.join("out");
    let storage = path.join("storage");
    let render = Command::new(env!("CARGO_BIN_EXE_alchemii"))
        .current_dir(path)
        .arg("run")
        .arg(&disc)
        .args(["--gpu", "--no-translate", "--out"])
        .arg(&out)
        .args(["--texture-dump", "on"])
        .args([
            "--",
            "--frames",
            "3",
            "--result",
            "gpu.json",
            "--record-render",
            "fixture.render",
        ])
        .arg("--storage")
        .arg(&storage)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&render.stderr);
    if !render.status.success() && stderr.contains("no compatible GPU adapter") {
        println!("Headless GPU replay fixture skipped: no compatible adapter");
        return;
    }
    assert!(render.status.success(), "{stderr}");
    let frames: Vec<serde_json::Value> =
        serde_json::from_slice(&fs::read(path.join("gpu.json")).unwrap()).unwrap();
    assert_eq!(frames.len(), 3);
    let expected = drawing_sha256();
    assert!(frames.iter().all(|frame| frame["sha256"] == expected));
    let mut keyed = b"AlchemiiTexture\x01\x08\x00\x01\x00\x01\x01".to_vec();
    keyed.extend([0x11; 32]);
    keyed.extend([0, 0, 1, 0, 1, 1, 0x80, 0x80]);
    let key: String = Sha256::digest(&keyed)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let dump = storage
        .join("texture-dumps")
        .join(game)
        .join("v1")
        .join(key)
        .join("0.png");
    assert_eq!(&fs::read(dump).unwrap()[..8], b"\x89PNG\r\n\x1a\n");

    let control = path.join("gpu-off.json");
    let off_storage = path.join("off-storage");
    let off = Command::new(out.join("alchemii-game"))
        .arg(&disc)
        .args([
            "--renderer",
            "gpu",
            "--texture-dump",
            "off",
            "--frames",
            "3",
            "--result",
        ])
        .arg(&control)
        .arg("--storage")
        .arg(&off_storage)
        .output()
        .unwrap();
    assert!(
        off.status.success(),
        "{}",
        String::from_utf8_lossy(&off.stderr)
    );
    assert_eq!(
        fs::read(control).unwrap(),
        fs::read(path.join("gpu.json")).unwrap()
    );
    assert!(!off_storage.join("texture-dumps").exists());

    let replay = Command::new(env!("CARGO_BIN_EXE_alchemii"))
        .current_dir(path)
        .args(["replay-render", "target/fixture.render", "--scale", "2"])
        .output()
        .unwrap();
    assert!(
        replay.status.success(),
        "{}",
        String::from_utf8_lossy(&replay.stderr)
    );
    let stdout = String::from_utf8(replay.stdout).unwrap();
    assert!(stdout.contains("3 frames, 2 draws, 1 shaders"), "{stdout}");
}

fn drawing_sha256() -> String {
    Sha256::digest(guest::expected_rgb())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
