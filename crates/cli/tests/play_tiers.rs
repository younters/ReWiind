#![cfg_attr(test, allow(clippy::unwrap_used))]

//! Spec 05c §8: Play v2 tier policies. Builds that differ only in `--play-tiers` and the
//! profile compute what exact computes.

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
#[path = "../../runtime/tests/graphics/guest.rs"]
mod guest;

use common::{Scratch, branch, d, fixture, load_word, mtspr, x};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const BLR: u32 = 0x4e80_0020;
const BCTRL: u32 = 0x4e80_0421;
const PARK: u32 = 0x4800_0000;
const RFI: u32 = 0x4c00_0064;
const SC: u32 = 0x4400_0002;

fn mflr(register: u32) -> u32 {
    x(register, 8, 0, 339, false)
}

/// `stwu r1, -16(r1)`, save LR.
fn enter(code: &mut Vec<u32>) {
    code.extend([d(37, 1, 1, -16), mflr(0), d(36, 0, 1, 20)]);
}

/// Restore LR, pop the frame, return.
fn leave(code: &mut Vec<u32>) {
    code.extend([d(32, 0, 1, 20), mtspr(0, 8), d(14, 1, 1, 16), BLR]);
}

/// The guest and the first instruction of each function the profiles name.
struct Guest {
    code: Vec<u32>,
    park: usize,
    hot: Vec<usize>,
}

/// A hot function calls a cold one that calls a hot one; a hot loop tail-branches into a
/// cold function and back; indirect calls through CTR go from each tier to the other; a callee
/// returns past the instruction after its call; recursion through alternating tiers passes
/// the depth limit. The result is published in LR.
fn crossing_guest() -> Guest {
    let mut code = Vec::new();
    let mut patches: Vec<(usize, &str, bool)> = Vec::new();
    let mut words: Vec<(usize, &str)> = Vec::new();
    load_word(&mut code, 1, 0x8001_0000);
    code.extend([d(14, 25, 0, 0), d(14, 3, 0, 1)]);
    patches.push((code.len(), "a", true));
    code.push(0);
    code.push(x(3, 25, 3, 266, false)); // add r25, r3, r25
    // Hot to cold through CTR.
    words.push((code.len(), "d"));
    load_word(&mut code, 12, 0);
    code.extend([mtspr(12, 9), BCTRL, x(3, 25, 3, 266, false)]);
    // A callee that returns two instructions further on.
    patches.push((code.len(), "e", true));
    code.push(0);
    code.extend([d(14, 25, 0, 0), d(14, 25, 0, 0)]);
    // G once as an ordinary call (r23 = 0), then the loop in F that branches into it.
    code.extend([d(14, 23, 0, 0), d(14, 24, 0, 5)]);
    patches.push((code.len(), "g", true));
    code.push(0);
    patches.push((code.len(), "f", true));
    code.push(0);
    // Recursion through alternating tiers, past the depth limit.
    code.push(d(14, 3, 0, 100));
    patches.push((code.len(), "r1", true));
    code.push(0);
    code.extend([x(3, 25, 3, 266, false), mtspr(25, 8)]);
    let park = code.len();
    code.push(PARK);

    let mut starts = std::collections::HashMap::new();
    // A (hot): r3 += 2, then B.
    starts.insert("a", code.len());
    enter(&mut code);
    code.push(d(14, 3, 3, 2));
    patches.push((code.len(), "b", true));
    code.push(0);
    leave(&mut code);
    // B (cold): r3 *= 3, then C.
    starts.insert("b", code.len());
    enter(&mut code);
    code.push(d(7, 3, 3, 3));
    patches.push((code.len(), "c", true));
    code.push(0);
    leave(&mut code);
    // C (hot leaf): r3 += 7.
    starts.insert("c", code.len());
    code.extend([d(14, 3, 3, 7), BLR]);
    // D (cold): r3 += 100, then C through CTR (cold to hot).
    starts.insert("d", code.len());
    enter(&mut code);
    code.push(d(14, 3, 3, 100));
    words.push((code.len(), "c"));
    load_word(&mut code, 12, 0);
    code.extend([mtspr(12, 9), BCTRL]);
    leave(&mut code);
    // E (cold leaf): return to LR + 8.
    starts.insert("e", code.len());
    code.extend([mflr(11), d(14, 11, 11, 8), mtspr(11, 8), BLR]);
    // F (hot): twenty rounds of r24 += 3 and G, which branches back while r23 is 1.
    starts.insert("f", code.len());
    code.extend([d(14, 23, 0, 1), d(14, 21, 0, 20), mtspr(21, 9)]);
    let round = code.len();
    code.push(d(14, 24, 24, 3));
    patches.push((code.len(), "g", false));
    code.push(0);
    let back = code.len();
    code.push((16 << 26) | (16 << 21) | (((round as i32 - back as i32) * 4) as u32 & 0xfffc));
    code.push(BLR);
    // G (cold): r25 += r24; with r23 set, branch back into F's loop, else return.
    starts.insert("g", code.len());
    code.extend([
        x(25, 25, 24, 266, false), // add r25, r25, r24
        d(11, 0, 23, 0),           // cmpwi r23, 0
        0x4182_0008,               // beq +8
    ]);
    let to_back = code.len();
    code.push(branch(to_back, back, false));
    code.push(BLR);
    // R1 (hot) and R2 (cold): r3 = n + r(n - 1), r(0) = 0, each calling the other.
    for (name, other) in [("r1", "r2"), ("r2", "r1")] {
        starts.insert(name, code.len());
        code.extend([d(11, 0, 3, 0), 0x4082_0008, BLR]);
        enter(&mut code);
        code.extend([d(36, 3, 1, 8), d(14, 3, 3, -1)]);
        patches.push((code.len(), other, true));
        code.push(0);
        code.extend([d(32, 4, 1, 8), x(3, 3, 4, 266, false)]);
        leave(&mut code);
    }
    for (at, name, link) in patches {
        code[at] = branch(at, starts[name], link);
    }
    for (at, name) in words {
        let address = common::ENTRY + 4 * starts[name] as u32;
        code[at] = d(15, 12, 0, (address >> 16) as i32);
        code[at + 1] = d(24, 12, 12, (address & 0xffff) as i32);
    }
    let hot = ["a", "c", "f", "r1"].map(|name| starts[name]).to_vec();
    Guest { code, park, hot }
}

/// `alchemii build` with `args`; the build directory and the build's log.
fn build(disc: &Path, out: &Path, args: &[&str]) -> (PathBuf, String) {
    let output = common::alchemii()
        .arg("build")
        .arg(disc)
        .arg("--out")
        .arg(out)
        .arg("--storage")
        .arg(out.with_extension("library"))
        .args(args)
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{args:?}: {log}");
    let dir = if args.contains(&"--play") {
        out.join("play-v2")
    } else {
        out.to_owned()
    };
    (dir, log)
}

/// A run's report and its `play_unwind_*` statistics.
fn run(dir: &Path, disc: &Path, extra: &[&str]) -> (Value, Vec<String>) {
    run_for(dir, disc, 2_000_000, extra)
}

/// `run` with a cycle limit.
fn run_for(dir: &Path, disc: &Path, cycles: u64, extra: &[&str]) -> (Value, Vec<String>) {
    let report = dir.join("report.json");
    let output = Command::new(dir.join("alchemii-game"))
        .current_dir(dir)
        .arg(disc)
        .args(["--headless", "--max-cycles"])
        .arg(cycles.to_string())
        .args(["--stats", "--report"])
        .arg(&report)
        .args(extra)
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{log}");
    let unwinds = log
        .lines()
        .filter(|line| line.starts_with("play_unwind_"))
        .map(str::to_owned)
        .collect();
    (
        serde_json::from_slice(&fs::read(report).unwrap()).unwrap(),
        unwinds,
    )
}

/// A profile of one entry per offset, with the section identity of `template`.
fn profile(path: &Path, template: &Value, offsets: &[usize]) {
    let entries: Vec<Value> = offsets
        .iter()
        .map(|&offset| {
            let mut entry = template.clone();
            entry["offset"] = (4 * offset as u64).into();
            entry["count"] = 1.into();
            entry
        })
        .collect();
    fs::write(path, serde_json::to_vec(&entries).unwrap()).unwrap();
}

/// The recorded entry in the parking loop, whose section identity the test profiles reuse.
fn recorded_template(dir: &Path, park: usize) -> Value {
    let recorded: Vec<Value> =
        serde_json::from_slice(&fs::read(dir.join(".cache/sampled-offsets.json")).unwrap())
            .unwrap();
    recorded
        .iter()
        .find(|entry| entry["offset"] == 4 * park as u64)
        .unwrap_or_else(|| panic!("no sample in the parking loop: {recorded:?}"))
        .clone()
}

fn assert_same_coverage(full: &Value, other: &Value, policy: &str) {
    for field in ["translated", "fallback"] {
        assert!(full[field].is_u64(), "missing or invalid {field}");
    }
    for reason in [
        "not_discovered",
        "unbound_module",
        "invalidated",
        "not_open_coded",
        "forced",
    ] {
        assert!(
            full["fallback_by_reason"][reason].is_u64(),
            "missing or invalid fallback_by_reason.{reason}"
        );
    }
    for field in ["translated", "fallback", "fallback_by_reason"] {
        assert_eq!(
            other[field], full[field],
            "{policy}: {field} differs from full"
        );
    }
}

/// Spec 05c §8 item 3: crossing tiers under each policy gives exact's results and the full
/// build's unwind counts.
#[test]
fn play_tiers_crossing_calls_transfers_and_depth_match_exact() {
    let guest = crossing_guest();
    let temp = Scratch::new();
    let root = temp.path();
    let disc = root.join("crossing.iso");
    fs::write(&disc, fixture(root, &guest.code, &[]).iso).unwrap();

    let (exact_dir, _) = build(&disc, &root.join("exact"), &[]);
    let (exact, _) = run(&exact_dir, &disc, &[]);
    let expected = exact["lr"].as_u64().unwrap();
    assert_ne!(expected, 0);

    let (full_dir, _) = build(&disc, &root.join("full"), &["--play"]);
    let (full, full_unwinds) = run(&full_dir, &disc, &["--play", "--learn-entries"]);
    assert_eq!(full["lr"], exact["lr"], "full differed from exact");
    // §4: the run report names the policy; exact builds name none.
    assert_eq!(full["play_tiers"], "full");
    assert!(exact.get("play_tiers").is_none(), "{exact}");
    assert!(
        full_unwinds
            .iter()
            .any(|line| line.starts_with("play_unwind_Depth=") && line != "play_unwind_Depth=0"),
        "the recursion did not reach the depth limit: {full_unwinds:?}"
    );

    let template = recorded_template(&full_dir, guest.park);
    let mut hot = guest.hot.clone();
    hot.push(guest.park);
    let hot_profile = root.join("hot.json");
    profile(&hot_profile, &template, &hot);
    let policies: [(&str, Vec<&str>); 2] = [
        ("compact", vec!["--play", "--play-tiers", "compact"]),
        (
            "profile",
            vec![
                "--play",
                "--play-tiers",
                "profile",
                "--play-profile",
                hot_profile.to_str().unwrap(),
            ],
        ),
    ];
    for (name, args) in policies {
        let (dir, log) = build(&disc, &root.join(name), &args);
        assert!(
            log.contains(&format!("play tiers: policy {name};")),
            "{log}"
        );
        let (report, unwinds) = run(&dir, &disc, &["--play"]);
        assert_eq!(report["lr"], exact["lr"], "{name} differed from exact");
        assert_eq!(report["play_tiers"], name);
        assert_eq!(unwinds, full_unwinds, "{name}: unwinds differ from full");
        assert_same_coverage(&full, &report, name);
    }
}

/// Spec 05c §8 items 8 and 9: a recorded list selects tiers, for this target and another;
/// a list of another section's bytes is ignored; `profile` without a list stops; builds
/// repeat; and `--play-tiers full` is the build without tiers.
#[test]
fn play_tiers_profile_selects_regions_and_stops_without_one() {
    let guest = crossing_guest();
    let temp = Scratch::new();
    let root = temp.path();
    let disc = root.join("crossing.iso");
    fs::write(&disc, fixture(root, &guest.code, &[]).iso).unwrap();
    let alchemii = || {
        let mut command = common::alchemii();
        command.arg("build").arg(&disc);
        command.arg("--storage").arg(root.join("library"));
        command
    };

    // (d) `profile` with no list stops with the message.
    {
        let policy = "profile";
        let out = root.join(format!("none-{policy}"));
        let output = alchemii()
            .arg("--out")
            .arg(&out)
            .args(["--play", "--play-tiers", policy])
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{log}");
        assert!(
            log.contains("needs a profile") && log.contains("--learn-entries --report"),
            "{log}"
        );
    }
    // `--play-tiers` needs `--play`, and a missing profile file is an error.
    let output = alchemii()
        .arg("--out")
        .arg(root.join("no-v2"))
        .args(["--play-tiers", "compact"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--play-tiers needs --play"));
    let output = alchemii()
        .arg("--out")
        .arg(root.join("missing"))
        .args(["--play", "--play-tiers", "compact", "--play-profile"])
        .arg(root.join("missing.json"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--play-profile"));

    // (9) `--play-tiers full` is the build without the option.
    let (plain, _) = build(&disc, &root.join("plain"), &["--play"]);
    let (full, _) = build(
        &disc,
        &root.join("full"),
        &["--play", "--play-tiers", "full"],
    );
    assert_eq!(
        common::module_text(&plain, "shard000"),
        common::module_text(&full, "shard000")
    );

    // (a) A recorded run's list, then a `profile` build in the same directory.
    run(&plain, &disc, &["--play", "--learn-entries"]);
    let template = recorded_template(&plain, guest.park);
    let recorded = plain.join(".cache/sampled-offsets.json");
    let mut list: Vec<Value> = serde_json::from_slice(&fs::read(&recorded).unwrap()).unwrap();
    // Name the hot functions as samples would.
    for &offset in &guest.hot {
        let mut entry = template.clone();
        entry["offset"] = (4 * offset as u64).into();
        list.push(entry);
    }
    fs::write(&recorded, serde_json::to_vec(&list).unwrap()).unwrap();
    let output = alchemii()
        .arg("--out")
        .arg(root.join("plain"))
        .args(["--play", "--play-tiers", "profile"])
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{log}");
    let tier_lines = |log: &str| -> Vec<String> {
        log.lines()
            .filter(|line| line.starts_with("play tiers: selected "))
            .map(str::to_owned)
            .collect()
    };
    let native = tier_lines(&log);
    assert_eq!(native.len(), 2, "{log}");
    // The sampled functions full, the rest compact, with the code size of each.
    let regions = |line: &str| -> usize {
        line.split(": ")
            .nth(2)
            .unwrap()
            .split(' ')
            .next()
            .unwrap()
            .parse()
            .unwrap()
    };
    assert!(regions(&native[0]) > guest.hot.len(), "{log}");
    assert!(regions(&native[1]) > 0, "{log}");
    for tier in ["full", "compact"] {
        assert!(
            log.lines()
                .any(|line| line.starts_with(&format!("play tiers: {tier}: "))
                    && line.contains("bytes per guest instruction")),
            "{log}"
        );
    }
    assert!(
        log.contains("profile files none") && log.contains(" ignored"),
        "{log}"
    );
    let (report, _) = run(&plain, &disc, &["--play"]);
    let expected = report["lr"].clone();

    // (b) The same list through `--play-profile` for another target is read the same way:
    // equal entry counts, and every hot region holds a named instruction. A target that cuts
    // regions as this one does selects the same regions; a Wasm target may cut them
    // differently. Both builds stop at their target, after the selection.
    let entry_counts = |log: &str| -> String {
        let at = log
            .find("profile entries ")
            .unwrap_or_else(|| panic!("{log}"));
        log[at..].lines().next().unwrap().to_owned()
    };
    let elsewhere = root.join("elsewhere.json");
    fs::copy(&recorded, &elsewhere).unwrap();
    let named: Vec<(u64, u64, u64)> = list
        .iter()
        .map(|entry| {
            (
                entry["module"].as_u64().unwrap(),
                entry["section"].as_u64().unwrap(),
                entry["offset"].as_u64().unwrap(),
            )
        })
        .collect();
    for (target, cuts_alike) in [
        ("alchemii-unknown-unknown", true),
        ("wasm32-alchemii-unknown", false),
    ] {
        let out = root.join(target);
        // Our own compiler refuses a target it does not know before the selection.
        let output = alchemii()
            .env("ALCHEMII_COMPILER", "llvm")
            .arg("--out")
            .arg(&out)
            .args(["--play", "--play-tiers", "profile", "--target", target])
            .arg("--play-profile")
            .arg(&elsewhere)
            .output()
            .unwrap();
        let other = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(
            entry_counts(&other),
            entry_counts(&log),
            "{target}: {other}"
        );
        if cuts_alike {
            assert_eq!(tier_lines(&other), native, "{other}");
        }
        let record: Value =
            serde_json::from_slice(&fs::read(out.join("play-v2/.cache/play-tiers.json")).unwrap())
                .unwrap();
        let mut hot = 0;
        for region in record["regions"].as_array().unwrap() {
            if region["tier"] != "full" {
                continue;
            }
            hot += 1;
            let holds = region["blocks"].as_array().unwrap().iter().any(|block| {
                let [module, section, offset, count] =
                    [0, 1, 2, 3].map(|i| block[i].as_u64().unwrap());
                named.iter().any(|&(m, s, o)| {
                    m == module && s == section && o >= offset && o < offset + 4 * count
                })
            });
            assert!(
                holds,
                "{target}: a hot region holds no named instruction: {region}"
            );
        }
        assert!(hot > guest.hot.len(), "{target}: {record}");
    }

    // (c) A list of a section that differs by one byte: every entry ignored, and the build
    // stops.
    let mut changed = guest.code.clone();
    changed[guest.park - 1] ^= 1;
    let bytes: Vec<u8> = changed.iter().flat_map(|word| word.to_be_bytes()).collect();
    let stale: Vec<Value> = list
        .iter()
        .map(|entry| {
            let mut entry = entry.clone();
            entry["section_sha256"] = alchemii_runtime::section_sha256(&bytes).into();
            entry
        })
        .collect();
    let distinct: std::collections::BTreeSet<_> = stale
        .iter()
        .map(|entry| entry["offset"].clone().to_string())
        .collect();
    let stale_path = root.join("stale.json");
    fs::write(&stale_path, serde_json::to_vec(&stale).unwrap()).unwrap();
    let output = alchemii()
        .arg("--out")
        .arg(root.join("stale"))
        .args(["--play", "--play-tiers", "profile", "--play-profile"])
        .arg(&stale_path)
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{log}");
    assert!(
        log.contains(&format!(
            "0 profile entries used, {} ignored",
            distinct.len()
        )),
        "{log}"
    );

    // (e) Two builds with the same inputs give the same code; a run computes what the first
    // did.
    let profile_args = [
        "--play",
        "--play-tiers",
        "profile",
        "--play-profile",
        elsewhere.to_str().unwrap(),
    ];
    let (first, first_log) = build(&disc, &root.join("first"), &profile_args);
    let (second, _) = build(&disc, &root.join("second"), &profile_args);
    assert_eq!(tier_lines(&first_log), native);
    let generated = |dir: &Path| -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = fs::read_dir(dir.join("generated/llvm"))
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                (
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    fs::read(&path).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    };
    assert_eq!(generated(&first), generated(&second));
    assert_eq!(run(&second, &disc, &["--play"]).0["lr"], expected);
}

/// The identity of the DOL text section holding `code`, for a profile entry.
fn section_template(code: &[u32]) -> Value {
    let bytes: Vec<u8> = code.iter().flat_map(|word| word.to_be_bytes()).collect();
    serde_json::json!({
        "module": 0,
        "section": 0,
        "section_sha256": alchemii_runtime::section_sha256(&bytes),
    })
}

/// Spec 05c §8 items 4–7: `exact`, `full`, `compact`, and `profile` with a profile naming the
/// instructions of `code` at `hot`. Each build
/// takes `args` as well. A `profile` build must select a full region.
fn policy_builds(
    root: &Path,
    disc: &Path,
    args: &[&str],
    code: &[u32],
    hot: &[usize],
) -> Vec<(&'static str, PathBuf)> {
    let with = |extra: &[&str]| -> Vec<String> {
        args.iter()
            .chain(extra)
            .map(|arg| arg.to_string())
            .collect()
    };
    let build_with = |name: &str, extra: &[&str]| -> PathBuf {
        let all = with(extra);
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        let (dir, log) = build(disc, &root.join(name), &all);
        if name.starts_with("profile") {
            assert!(
                log.contains(&format!("profile entries {} used, 0 ignored", hot.len())),
                "{log}"
            );
            assert!(
                !log.contains("play tiers: selected full: 0 regions"),
                "{log}"
            );
        }
        dir
    };
    let exact = build_with("exact", &[]);
    let full = build_with("full", &["--play"]);
    let hot_profile = root.join("hot.json");
    profile(&hot_profile, &section_template(code), hot);
    let hot_profile = hot_profile.to_str().unwrap().to_owned();
    let mut builds = vec![("exact", exact), ("full", full)];
    builds.push((
        "compact",
        build_with("compact", &["--play", "--play-tiers", "compact"]),
    ));
    {
        let policy = "profile";
        let dir = build_with(
            policy,
            &[
                "--play",
                "--play-tiers",
                policy,
                "--play-profile",
                &hot_profile,
            ],
        );
        builds.push((policy, dir));
    }
    builds
}

/// `rlwinm r25, r25, 7, 0, 31` then `xor r25, r25, rS`: fold a result into r25.
fn mix(code: &mut Vec<u32>, register: u32) {
    code.push((21 << 26) | (25 << 21) | (25 << 16) | (7 << 11) | (31 << 1));
    code.push(x(25, 25, register, 316, false));
}

/// The fold of `mix` over `values`.
fn mixed(values: &[u32]) -> u32 {
    values
        .iter()
        .fold(0u32, |acc, &value| acc.rotate_left(7) ^ value)
}

const ISYNC: u32 = 0x4c00_012c;
const SYNC: u32 = 0x7c00_04ac;

/// Store `words` from `address` on, then `icbi` each line and `isync`.
fn install(code: &mut Vec<u32>, address: u32, words: &[u32]) {
    load_word(code, 4, address);
    for (index, &word) in words.iter().enumerate() {
        load_word(code, 5, word);
        code.push(d(36, 5, 4, 4 * index as i32));
    }
    code.extend([x(0, 0, 4, 982, false), SYNC, ISYNC]);
}

const WIDENING_INPUTS: [u32; 8] = [
    0x0000_0000,
    0x8000_0000,
    0x0000_0001,
    0x807f_ffff,
    0x7f80_0000,
    0xff80_0000,
    0x7fc1_2345,
    0xff80_00a5,
];
const COPY_MARKER: u32 = 0x1964_3580;

/// Reproduce the drawing guest's pre-store checksum. The GPU can leave
/// either the earlier black row or the copied grey row in guest RAM.
fn drawing_checksum(y: u8, check_widening: bool) -> u32 {
    let pair = u32::from_be_bytes([y, 128, y, 128]);
    let mut words = Vec::new();
    if check_widening {
        words.extend([pair, pair]);
        for bits in WIDENING_INPUTS {
            let wide = alchemii_ppc::widen_single(bits);
            words.extend([bits, bits, (wide >> 32) as u32, wide as u32]);
        }
    }
    words.extend([128, pair & 0xffff, pair, pair >> 16, 0, pair, pair]);
    mixed(&words)
}

/// The drawing guest of items 4 and 5: a textured draw, then from a cold function stores
/// into the texture it cached, into the block after it and across the two, and the second
/// draw's FIFO writes; then the copy to RAM, and from another cold function loads of the
/// copy's bytes at widths 1, 2, 4 and 8 and one straddling the copy line below it. The
/// loads are folded into LR.
fn drawing_guest(check_widening: bool, enable_pse: bool) -> (Vec<u32>, Vec<usize>) {
    use guest::*;
    use alchemii_runtime::hw::{CP, FIFO, PE, PI, VI};
    const PALETTE: u32 = 0x9800;
    const TEXTURE: u32 = PALETTE + 32;
    let address = |physical: u32| {
        if physical < 0x0800_0000 {
            physical | 0x8000_0000
        } else {
            physical | 0xc000_0000
        }
    };
    let store = |code: &mut Vec<u32>, physical: u32, value: u32, half: bool| {
        load_word(code, 4, address(physical));
        load_word(code, 5, value);
        code.push(if half { 0xb0a4_0000 } else { 0x90a4_0000 });
    };
    let send = |code: &mut Vec<u32>, stream: &[u8]| {
        load_word(code, 4, address(FIFO));
        for word in fifo_words(stream) {
            load_word(code, 5, word);
            code.push(0x90a4_0000);
        }
    };
    let draw = |z: f32| {
        let mut commands = Vec::new();
        let [a, b, c, d] = rectangle(8.0, 2.0, z);
        draw_command(
            &mut commands,
            0x90,
            &[a, b, c, a, c, d],
            Some(&[[0.0; 2]; 6]),
        );
        commands
    };
    let mut code = Vec::new();
    let mut calls = Vec::new();
    for (offset, value) in [(12, 0x8000), (16, 0x8fe0), (20, 0x8000)] {
        store(&mut code, PI + offset, value, false);
    }
    for (offset, value) in [
        (0x20, 0x8000u32),
        (0x24, 0x8fe0),
        (0x34, 0x8000),
        (0x38, 0x8000),
    ] {
        store(&mut code, CP + offset, value.rotate_left(16), false);
    }
    store(&mut code, CP + 2, 0x11, true);
    store(&mut code, PE + 8, 2, true);
    // IA8 entries: 1 is the drawing's grey, 2 a darker opaque grey the rewritten texels use.
    store(&mut code, PALETTE, 0x0000_8080, false);
    store(&mut code, PALETTE + 4, 0x40ff_0000, false);
    for i in 0..16 {
        store(&mut code, TEXTURE + 4 * i, 0x1111_1111, false);
    }
    let mut setup = projection(16, 2);
    texture_coordinates(&mut setup);
    xf(&mut setup, 0x1009, &[1]);
    xf(&mut setup, 0x100c, &[0x8080_80ff]);
    xf(&mut setup, 0x100e, &[0x6]);
    xf(&mut setup, 0x603, &[0xffff_ffff]);
    bp_commands(
        &mut setup,
        &[
            (0x64, PALETTE >> 5),
            (0x65, 1 << 10),
            (0x94, TEXTURE >> 5),
            (0x88, 8 << 20),
            (0xc0, 0x8_f8af),
            (0x40, 0x13),
            (0x41, 0x4a9),
            (0x4b, COPY_OUT >> 5),
            (0x4a, 15),
            (0x4d, 1),
            (0x53, FILTER_CENTER),
            (0x51, 0xffffff),
            (0x52, 1 << 11 | 1 << 14),
        ],
    );
    send(&mut code, &setup);
    send(&mut code, &draw(-0.5));
    calls.push((code.len(), "stores"));
    code.push(0);
    send(&mut code, &bp(0x52, 1 << 14));
    for (offset, value) in [
        (4, 10),
        (0x1c, COPY_OUT),
        (0x48, 0x0102_0000),
        (0, 0x0011_0005),
    ] {
        store(&mut code, VI + offset, value, false);
    }
    if enable_pse {
        load_word(&mut code, 9, alchemii_ppc::HID2_PSE);
        code.push(mtspr(9, 920));
    }
    calls.push((code.len(), "loads"));
    code.push(0);
    code.push(mtspr(25, 8));
    if check_widening {
        // Keep LR as evidence of the original loads. After a partial overwrite,
        // check the immediate load and force the adjacent pending bytes through
        // lmw's checked path. A lost store hook lets the copy clobber the marker.
        load_word(&mut code, 4, address(COPY_OUT));
        load_word(&mut code, 5, COPY_MARKER);
        code.extend([
            d(36, 5, 4, 0),  // stw r5,0(r4)
            d(32, 7, 4, 0),  // lwz r7,0(r4)
            d(46, 30, 4, 0), // lmw r30,0(r4)
            d(14, 25, 0, 0),
        ]);
        for reg in [7, 30, 31] {
            mix(&mut code, reg);
        }
        code.push(d(14, 1, 25, 0)); // publish the post-store checksum in SP
    }
    let park = code.len();
    code.push(PARK);

    // Cold: the store hooks, then the second draw through the write-gather pipe.
    let stores = code.len();
    store(&mut code, TEXTURE + 30, 0x2222_3333, false); // across the boundary
    store(&mut code, TEXTURE + 32, 0x3333_3333, false); // the next block
    store(&mut code, TEXTURE, 0x2222_2222, false); // the cached texture
    send(&mut code, &draw(-0.25));
    code.push(BLR);
    // Cold: loads of the copy, at each width and across the copy line below it.
    let loads = code.len();
    load_word(&mut code, 4, address(COPY_OUT));
    load_word(&mut code, 6, address(0x9000));
    code.push(d(14, 25, 0, 0));
    if check_widening {
        // Read the pending copy through a mixed word group, then exercise
        // finite and exceptional widening paths. Fold both halves of every
        // double into the guest result, including the sign and NaN payload.
        code.extend([
            d(48, 1, 4, 0),
            d(32, 5, 4, 4),
            d(48, 2, 4, 8),
            d(32, 7, 4, 12),
        ]);
        mix(&mut code, 5);
        mix(&mut code, 7);
        for bits in WIDENING_INPUTS {
            load_word(&mut code, 5, bits);
            code.extend([
                d(36, 5, 6, 0),
                d(48, 1, 6, 0),
                d(48, 2, 6, 0),
                d(52, 1, 6, 4),
                d(52, 2, 6, 8),
                0xfc40_0890, // fmr f2,f1
                d(54, 2, 6, 16),
            ]);
            for offset in [4, 8, 16, 20] {
                code.push(d(32, 5, 6, offset));
                mix(&mut code, 5);
            }
        }
    }
    for word in [
        d(34, 5, 4, 1),  // lbz
        d(40, 5, 4, 2),  // lhz
        d(32, 5, 4, 4),  // lwz
        d(32, 5, 4, -2), // lwz across the line boundary
        d(32, 5, 4, 36), // lwz in the second row
    ] {
        code.push(word);
        mix(&mut code, 5);
    }
    code.extend([d(50, 1, 4, 8), d(54, 1, 6, 0)]); // lfd, stfd
    for offset in [0, 4] {
        code.push(d(32, 5, 6, offset));
        mix(&mut code, 5);
    }
    code.push(BLR);
    for (at, name) in calls {
        code[at] = branch(at, if name == "stores" { stores } else { loads }, true);
    }
    (code, vec![0, park])
}

/// Spec 05c §8 items 4 and 5. Hold the renderer and copy policy fixed when
/// comparing loads and store hooks in cold code across compilation tiers.
#[test]
fn play_tiers_copies_and_store_hooks_from_cold_code_match_full() {
    let temp = Scratch::new();
    let root = temp.path();
    let (code, hot) = drawing_guest(false, false);
    let disc = root.join("drawing.iso");
    fs::write(
        &disc,
        common::fixture_with_data_address(root, &code, &[], common::DATA).iso,
    )
    .unwrap();
    let builds = policy_builds(root, &disc, &["--gpu"], &code, &hot);
    // The GPU renderer, where the platform's back end (Metal on macOS, Vulkan elsewhere)
    // runs it.
    let gpu = {
        let (_, full) = &builds[1];
        let output = Command::new(full.join("alchemii-game"))
            .current_dir(full)
            .arg(&disc)
            .args(["--headless", "--renderer", "gpu", "--frames", "1"])
            .output()
            .unwrap();
        if !output.status.success() {
            println!(
                "GPU renderer unavailable: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        output.status.success()
    };
    let observe = |dir: &Path, play: bool, renderer: &str, exact_copies: bool| {
        let mut command = Command::new(dir.join("alchemii-game"));
        command
            .current_dir(dir)
            .arg(&disc)
            .args([
                "--headless",
                "--max-cycles",
                "200000000",
                "--report",
                "report.json",
            ])
            .args(["--frames", "3", "--frame-hashes", "--renderer", renderer]);
        if play {
            command.arg("--play");
        }
        if exact_copies {
            command.arg("--exact-copies");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{renderer}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value =
            serde_json::from_slice(&fs::read(dir.join("report.json")).unwrap()).unwrap();
        let frames: Vec<Value> =
            serde_json::from_slice(&fs::read(dir.join("frames.json")).unwrap()).unwrap();
        (report, frames)
    };
    // The first copy clears the row to black. The second writes grey.
    // Reproduce the guest's lbz, lhz, lwz (including the straddling load),
    // then both halves of the double. The row below the copy is untouched.
    let (previous, copied) = (drawing_checksum(16, false), drawing_checksum(44, false));
    let mut cases = vec![("software", false)];
    if gpu {
        cases.extend([("gpu", false), ("gpu", true)]);
    }
    let mut reference_frames = None;
    for (renderer, exact_copies) in cases {
        let (exact, exact_frames) = observe(&builds[0].1, false, renderer, exact_copies);
        assert_eq!(exact["lr"], copied, "Exact ({renderer})");
        assert_eq!(exact_frames.len(), 3);
        if let Some(reference) = &reference_frames {
            assert_eq!(&exact_frames, reference, "Exact ({renderer}) frames");
        } else {
            reference_frames = Some(exact_frames.clone());
        }
        let (full, full_frames) = observe(&builds[1].1, true, renderer, exact_copies);
        // 05 §10.2.2 permits a Play CPU load before a pending GPU copy
        // resolves to see the previous row. Scan-out must see the new one.
        if renderer == "gpu" && !exact_copies {
            assert!(
                full["lr"] == copied || full["lr"] == previous,
                "unexpected copy data: {}",
                full["lr"]
            );
        } else {
            assert_eq!(full["lr"], exact["lr"], "full ({renderer})");
        }
        assert_eq!(full_frames, exact_frames, "full ({renderer}) frames");
        for (name, dir) in &builds[2..] {
            let (report, frames) = observe(dir, true, renderer, exact_copies);
            assert_eq!(
                report["lr"], full["lr"],
                "{name} ({renderer}) differed from full"
            );
            assert_eq!(
                frames, full_frames,
                "{name} ({renderer}) frames differ from full"
            );
        }
    }
}

/// Spec 05c §8 items 4 and 5 on the GPU renderer through the web page: the drawing guest
/// built for the web under each policy and captured in a WebGPU browser. Play tiers
/// must agree on the pending bytes. After the store, every tier must match Exact.
/// Set ALCHEMII_CHROME (and ALCHEMII_CHROME_FLAGS, ALCHEMII_CHROME_HEADED as the
/// host needs); ALCHEMII_WEB_FIXTURE keeps the builds and captures.
#[test]
#[ignore = "requires offline wasm32 tooling, Node and a WebGPU Chrome (ALCHEMII_CHROME)"]
fn play_tiers_web_gpu_copies_and_store_hooks_match_full() {
    for enable_pse in [false, true] {
        check_web_gpu_copies(enable_pse);
    }
}

fn check_web_gpu_copies(enable_pse: bool) {
    use std::io::{BufRead as _, BufReader};
    use std::process::Stdio;

    assert!(
        std::env::var_os("ALCHEMII_CHROME").is_some(),
        "set ALCHEMII_CHROME to a Chrome with WebGPU"
    );
    let temp = Scratch::new();
    let root = std::env::var_os("ALCHEMII_WEB_FIXTURE")
        .map(PathBuf::from)
        .unwrap_or_else(|| temp.path().join("web"))
        .join(if enable_pse { "pse-on" } else { "pse-off" });
    fs::create_dir_all(&root).unwrap();
    let (code, hot) = drawing_guest(true, enable_pse);
    let disc = root.join("drawing.iso");
    fs::write(
        &disc,
        common::fixture_with_data_address(&root, &code, &[], common::DATA).iso,
    )
    .unwrap();
    let builds = policy_builds(&root, &disc, &["--target", "web"], &code, &hot);
    for (name, dir) in &builds {
        let workers: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|file| file.starts_with("graphics-") && file.ends_with(".wasm"))
            .collect();
        assert_eq!(workers, ["graphics-bindings_bg.wasm"], "{name}");
    }
    let attempt = |name: &str, dir: &Path| -> (Output, PathBuf) {
        let log = root.join(format!("serve-{name}.log"));
        let mut server = common::alchemii()
            .arg("serve")
            .arg(dir)
            .args(["--port", "0", "--storage"])
            .arg(root.join("library"))
            .stdout(Stdio::piped())
            .stderr(fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let mut url = String::new();
        BufReader::new(server.stdout.take().unwrap())
            .read_line(&mut url)
            .unwrap();
        let out = root.join(format!("capture-{name}"));
        let result = Command::new("node")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/web/capture-check.mjs"))
            .arg(url.trim())
            .arg(&disc)
            .arg(&out)
            .arg(if name == "exact" { "exact" } else { "play" })
            .args(["3", "200000000"])
            .output();
        let _ = server.kill();
        let _ = server.wait();
        (result.unwrap(), out)
    };
    let capture = |name: &str, dir: &Path| -> (Value, Value) {
        let (output, out) = attempt(name, dir);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{name}: {stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        println!("{name}: {}", stdout.trim());
        let status: Value = serde_json::from_str(stdout.trim()).unwrap();
        assert_eq!(
            status["page_errors"],
            serde_json::json!([]),
            "{name}: {stdout}"
        );
        let launch_failure = match name {
            "launch-failure" => Some("Test canvas failure"),
            "first-image" | "first-upload" => Some("The GPU ran out of memory."),
            _ => None,
        };
        if let Some(message) = launch_failure {
            assert_eq!(status["renderer"], "software", "{stdout}");
            assert!(
                status["notice"].as_str().unwrap().contains(message),
                "{stdout}"
            );
        } else {
            assert_eq!(status["renderer"], "gpu", "{name} did not run on WebGPU");
            if name == "exact" {
                assert!(
                    status["copy_reads"].as_u64().unwrap() > 0,
                    "Exact never read a pending GPU copy"
                );
            }
        }
        let read = |kind: &str| -> Value {
            serde_json::from_slice(&fs::read(out.join(format!("{kind}.json"))).unwrap()).unwrap()
        };
        let report = read("report");
        let grey = u32::from_be_bytes([44, 128, 44, 128]);
        assert_eq!(
            report["sp"],
            mixed(&[COPY_MARKER, COPY_MARKER, grey]),
            "{name}: the copy overtook the store or lost adjacent bytes"
        );
        (report, read("frames"))
    };
    let (exact, exact_frames) = capture("exact", &builds[0].1);
    assert_eq!(exact["lr"], drawing_checksum(44, true));
    let (full, full_frames) = capture("full", &builds[1].1);
    assert!(
        full["lr"] == exact["lr"] || full["lr"] == drawing_checksum(16, true),
        "unexpected pre-store copy data: {}",
        full["lr"]
    );
    // The first mixed lfs/lwz span in LLVM Play takes the checked path with
    // PSE off. With PSE on that span and the subsequent 1/2/4/8-byte loads
    // (including the straddling lwz) see the earlier row. lmw always checks.
    assert_eq!(
        full["lr"],
        drawing_checksum(if enable_pse { 16 } else { 44 }, true),
        "Play chose different copy bytes with PSE={enable_pse}"
    );
    assert_eq!(full_frames, exact_frames, "full frames differ from exact");
    for (name, dir) in &builds[2..] {
        let (report, frames) = capture(name, dir);
        assert_eq!(report["lr"], full["lr"], "{name} differed from full");
        assert_eq!(frames, full_frames, "{name} frames differ from full");
    }

    if enable_pse {
        return;
    }

    // Exercise real encoder, cache and capture paths with an unusable
    // resource. Keep the injection in the fixture, out of the shipped worker.
    // A capture's own buffer is retried. A failure inside a command is not:
    // the worker must stop before the canvas or the machine sees its field.
    let dir = &builds[1].1;
    let worker = dir.join("graphics-worker.mjs");
    let source = fs::read_to_string(&worker).unwrap();
    let ready = "const renderer = await Graphics.create(canvas);";
    assert!(source.contains(ready));
    let inject = |label: &str, shows: u32| {
        let injected = source.replace(
            ready,
            &format!("injectAllocationFailure(Graphics, {label:?}, {shows});\n        {ready}"),
        );
        fs::write(
            &worker,
            injected + "\n" + include_str!("web/allocation-failures.mjs"),
        )
        .unwrap();
    };
    for (name, label) in [
        // Nothing was shown yet, so the page restarts in software by itself.
        ("first-image", "GX image"),
        ("first-upload", "GX draw upload"),
        ("readback", "GX read-back"),
    ] {
        inject(label, 0);
        let (report, frames) = capture(name, dir);
        let expected = if name == "readback" { &full } else { &exact };
        assert_eq!(report["lr"], expected["lr"], "{name}");
        assert_eq!(frames, full_frames, "{name}: a failure changed a field");
    }
    inject("GX image", 1);
    let (output, out) = attempt("later-image", dir);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "played on after a failure");
    assert!(
        stderr.contains("WebGPU stopped. The GPU ran out of memory. Press Start to retry"),
        "{stderr}"
    );
    assert!(!out.join("frames.json").exists());
    // Exercise the optional stale-depth path on the same three fields.
    // Only the first request should allocate a colour/depth staging pair.
    let configure = "renderer.configure((bytes[0] & 1) !== 0, (bytes[0] & 2) !== 0);";
    assert!(source.contains(configure));
    let depth = source.replace(configure, "renderer.configure(true, (bytes[0] & 2) !== 0);");
    let probe = include_str!("web/depth-readback.mjs");
    fs::write(&worker, depth.replace(ready, &format!("{ready}\n{probe}"))).unwrap();
    let (stale, stale_frames) = capture("depth-reuse", dir);
    assert_eq!(stale["lr"], full["lr"]);
    assert_eq!(stale_frames, full_frames, "stale depth changed scanout");

    // Reject initialization after the worker reports its capabilities.
    // The machine is waiting on the graphics ring and must wake and
    // restart cleanly with the same input, disc and execution mode.
    fs::write(
        &worker,
        source.replace(
            ready,
            &format!(
                r#"{ready}
        Graphics.prototype.prepare_start = () => {{ throw new Error("Test canvas failure"); }};"#
            ),
        ),
    )
    .unwrap();
    let (software, recovered_software) = capture("launch-failure", dir);
    fs::write(&worker, source).unwrap();
    assert_eq!(software["lr"], exact["lr"]);
    assert_eq!(
        recovered_software, full_frames,
        "lost fields on software retry"
    );
}

/// Spec 05c §8 item 6: instructions of a hot function, a cold one and code outside every
/// section (the undiscovered-instruction cache, invalidated through the uncached alias)
/// rewritten, run before `icbi` (old code) and after it (new code).
#[test]
fn play_tiers_changed_code_runs_old_before_icbi_and_new_after() {
    const RAM_CODE: u32 = 0x8002_0000;
    let mut code = vec![d(14, 25, 0, 0)];
    install(&mut code, RAM_CODE, &[d(14, 3, 0, 1000), BLR]);
    let mut calls = Vec::new();
    let mut addresses = Vec::new();
    for round in 0..3 {
        if round == 1 {
            for (name, value) in [("hot", 20), ("cold", 200)] {
                load_word(&mut code, 5, d(14, 3, 0, value));
                addresses.push((code.len(), name));
                code.extend([0, 0]); // the function's address into r4
                code.push(d(36, 5, 4, 0));
            }
            load_word(&mut code, 4, RAM_CODE);
            load_word(&mut code, 5, d(14, 3, 0, 2000));
            code.push(d(36, 5, 4, 0));
        }
        if round == 2 {
            for name in ["hot", "cold"] {
                addresses.push((code.len(), name));
                code.extend([0, 0]);
                code.push(x(0, 0, 4, 982, false));
            }
            load_word(&mut code, 4, RAM_CODE | 0x4000_0000);
            code.extend([x(0, 0, 4, 982, false), SYNC, ISYNC]);
        }
        for name in ["hot", "cold"] {
            calls.push((code.len(), name));
            code.push(0);
            mix(&mut code, 3);
        }
        load_word(&mut code, 12, RAM_CODE);
        code.extend([mtspr(12, 9), BCTRL]);
        mix(&mut code, 3);
    }
    code.push(mtspr(25, 8));
    let park = code.len();
    code.push(PARK);
    let hot = code.len();
    code.extend([d(14, 3, 0, 10), BLR]);
    let cold = code.len();
    code.extend([d(14, 3, 0, 100), BLR]);
    let target = |name: &str| if name == "hot" { hot } else { cold };
    for (at, name) in calls {
        code[at] = branch(at, target(name), true);
    }
    for (at, name) in addresses {
        let address = common::ENTRY + 4 * target(name) as u32;
        code[at] = d(15, 4, 0, (address >> 16) as i32);
        code[at + 1] = d(24, 4, 4, (address & 0xffff) as i32);
    }

    let temp = Scratch::new();
    let root = temp.path();
    let disc = root.join("changed.iso");
    fs::write(&disc, fixture(root, &code, &[]).iso).unwrap();
    let builds = policy_builds(root, &disc, &[], &code, &[0, hot, park]);
    let expected = mixed(&[10, 100, 1000, 10, 100, 1000, 20, 200, 2000]);
    for (name, dir) in &builds {
        let play: &[&str] = if *name == "exact" { &[] } else { &["--play"] };
        let (report, _) = run(dir, &disc, play);
        assert_eq!(
            report["lr"].as_u64(),
            Some(u64::from(expected)),
            "{name}: old code before icbi, new code after"
        );
    }
}

fn web_report(dir: &Path, disc: &Path, cycles: u64) -> Value {
    let output = Command::new("node")
        .arg(dir.join("node-check.mjs"))
        .arg(disc)
        .arg(dir.join("probe"))
        .arg("--cycles")
        .arg(cycles.to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&fs::read(dir.join("probe-report.json")).unwrap()).unwrap()
}

/// A due decrementer waits across a forward transfer until a backward
/// call or the periodic service point. Compare the generated machines
/// with the exact guest at the instruction where the handler starts.
#[test]
fn play_delivers_the_decrementer_at_the_exact_service_point() {
    for (name, dec, stop) in [("call", 1, 29), ("interval", 169, 2053)] {
        let mut code = vec![
            d(14, 5, 0, dec),
            mtspr(5, 22),
            x(5, 0, 0, 83, false),
            d(24, 5, 5, 0x8000),
            x(5, 0, 0, 146, false),
        ];
        // DEC becomes due at 24 or 2040. Setting EE at cycle 5 starts
        // the 2048-instruction interval. Jump over the call target.
        let add = d(14, 3, 3, 1);
        code.resize(23, add);
        code.extend([branch(23, 25, false), PARK]);
        if name == "call" {
            code.extend([add; 4]);
            code.push(branch(29, 24, true));
        } else {
            code.resize(2060, add);
        }
        code.push(PARK);
        let temp = Scratch::new();
        let root = temp.path();
        let disc = root.join("decrementer.iso");
        fs::write(&disc, fixture(root, &code, &[]).iso).unwrap();
        let exact = build(&disc, &root.join("exact"), &[]).0;
        let native = build(&disc, &root.join("native"), &["--play"]).0;
        let web = build(&disc, &root.join("web"), &["--target", "web", "--play"]).0;
        let start = if name == "call" { 23 } else { stop - 1 };
        for cycle in start..=stop {
            let report = run_for(&exact, &disc, cycle, &[]).0;
            let handler = &report["first_exceptions"]["2304"];
            if cycle == stop {
                assert_eq!(handler["cycle"], stop, "{name} exact {handler}");
                assert_eq!(report["exception_counts"]["2304"], 1);
                let resume = if name == "call" { 24 } else { 2054 };
                assert_eq!(handler["srr0"], common::ENTRY + 4 * resume);
                assert_eq!(report["pc"], 0x900);
            } else {
                assert!(handler.is_null());
            }
            for (target, got) in [
                ("native", run_for(&native, &disc, cycle, &[]).0),
                ("wasm", web_report(&web, &disc, cycle)),
            ] {
                for key in [
                    "pc",
                    "lr",
                    "sp",
                    "msr",
                    "first_exceptions",
                    "exception_counts",
                ] {
                    assert_eq!(got[key], report[key], "{name} {cycle} {target} {key}");
                }
            }
        }
    }
}

/// Spec 05c §8 item 7: a decrementer exception taken in a cold loop, and a run stopped at the
/// requested address after a cold function's `sc`, at the guest cycles of the `full` build.
#[test]
fn play_tiers_events_in_cold_code_keep_the_full_builds_cycles() {
    let mut code = vec![d(14, 25, 0, 0), d(14, 24, 0, 0), d(14, 28, 0, 0)];
    // The handler records the time base and SRR0, then returns.
    install(
        &mut code,
        0x8000_0900,
        &[
            x(26, 12, 8, 371, false),
            x(27, 26, 0, 339, false),
            d(14, 28, 0, 1),
            RFI,
        ],
    );
    install(&mut code, 0x8000_0c00, &[PARK]);
    // MSR[EE], then the decrementer.
    code.extend([
        x(5, 0, 0, 83, false),
        d(24, 5, 5, 0x8000),
        x(5, 0, 0, 146, false),
    ]);
    code.extend([d(14, 5, 0, 20000), mtspr(5, 22)]);
    let call = code.len();
    code.push(0);
    for register in [24, 26, 27] {
        mix(&mut code, register);
    }
    code.push(mtspr(25, 8));
    let leave = code.len();
    code.push(0);
    // Cold: count until the handler has run.
    let timed = code.len();
    code.extend([d(14, 24, 24, 1), d(11, 0, 28, 0), 0x4182_fff8, BLR]);
    // Cold: the system call whose vector is the stop address of `--guest-result`.
    let stop = code.len();
    code.extend([x(25, 3, 25, 444, false), SC]);
    code[call] = branch(call, timed, true);
    code[leave] = branch(leave, stop, false);

    let temp = Scratch::new();
    let root = temp.path();
    let disc = root.join("timed.iso");
    fs::write(&disc, fixture(root, &code, &[]).iso).unwrap();
    let builds = policy_builds(root, &disc, &[], &code, &[0]);
    let stopped = |dir: &Path, play: bool| -> String {
        let output = Command::new(dir.join("alchemii-game"))
            .current_dir(dir)
            .arg(&disc)
            .args(["--headless", "--guest-result", "--max-cycles", "2000000"])
            .args(if play { &["--play"][..] } else { &[] })
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success(),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let line = stdout
            .lines()
            .find(|line| line.starts_with("result="))
            .unwrap_or_else(|| panic!("{stdout}"));
        // The result and the guest cycle of the stop, without the host-only fields.
        line.split(' ')
            .filter(|field| field.starts_with("result=") || field.starts_with("cycles="))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let (exact, _) = run(&builds[0].1, &disc, &[]);
    let (full, _) = run(&builds[1].1, &disc, &["--play"]);
    assert_ne!(full["lr"], 0);
    println!("exact lr {} full lr {}", exact["lr"], full["lr"]);
    let full_stop = stopped(&builds[1].1, true);
    assert_eq!(
        full_stop.split(' ').next(),
        Some(format!("result={}", full["lr"]).as_str()),
        "{full_stop}"
    );
    for (name, dir) in &builds[2..] {
        let (report, _) = run(dir, &disc, &["--play"]);
        assert_eq!(
            report["lr"], full["lr"],
            "{name}: the exception came at another cycle"
        );
        assert_eq!(report["cycles"], full["cycles"], "{name}");
        assert_eq!(stopped(dir, true), full_stop, "{name}: the stop");
    }
}

/// Where the DSP guest's data lies (as in `dsp_boot.rs`).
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
        d(40, 5, 4, offset),
        d(28, 5, 5, mask),
        if set { 0x4182_fff8 } else { 0x4082_fff8 },
    ]);
}

fn check_word(code: &mut Vec<u32>, offset: i32, value: u32, failures: &mut Vec<usize>) {
    code.push(d(32, 6, 4, offset));
    load_word(code, 5, value);
    code.push(x(0, 6, 5, 0, false));
    failures.push(code.len());
    code.push(0);
}

/// The DSP boot program of `dsp_boot.rs`, with the word the DSP's DMA round trip copies
/// stored by a cold function just before the mail that starts it, and the result (42, or
/// 0 on a failed check) published in LR. Returns the code and its success park.
fn dsp_guest(upload_length: usize) -> (Vec<u32>, usize) {
    let mut code = Vec::new();
    let mut failures = Vec::new();
    load_word(&mut code, 4, 0xcc00_5000);
    write_half(&mut code, 0x0a, 0x08ac);
    write_half(&mut code, 0x0a, 0x08ad);
    wait_bit(&mut code, 0x0a, 1, false);
    code.push(d(32, 5, 4, 4));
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
    let call = code.len();
    code.push(0);
    write_word(&mut code, 0, 0x1357_55aa);
    wait_bit(&mut code, 4, 0x8000, true);
    check_word(&mut code, 4, 0xa468_55aa, &mut failures);
    wait_bit(&mut code, 0x0a, 0x80, true);
    load_word(&mut code, 4, DATA);
    check_word(&mut code, 0x60, 0x89ab_cdef, &mut failures);
    code.extend([d(14, 3, 0, 42), mtspr(3, 8)]);
    let park = code.len();
    code.push(PARK);
    let failure = code.len();
    code.extend([d(14, 3, 0, 0), mtspr(3, 8), PARK]);
    for index in failures {
        code[index] = 0x4082_0000 | (((failure - index) as u32 * 4) & 0xfffc);
    }
    // Cold: the store into memory the DSP's DMA reads.
    let store = code.len();
    load_word(&mut code, 7, DATA);
    load_word(&mut code, 8, 0x89ab_cdef);
    code.extend([d(36, 8, 7, 0x40), BLR]);
    code[call] = branch(call, store, true);
    (code, park)
}

/// Spec 05c §8 item 5 (DSP): a store from cold code into memory the DSP reads while it runs
/// on its own thread (`--fast=dsp`, which tracks the memory it reads) reaches the DSP
/// under each policy.
#[test]
fn play_tiers_stores_from_cold_code_reach_the_dsp() {
    let temp = Scratch::new();
    let root = temp.path();
    let samples: [[i16; 2]; 8] =
        std::array::from_fn(|i| if i < 4 { [600, -400] } else { [-600, 400] });
    let upload = dsp_program(samples);
    let mut data = vec![0; 0x80];
    data.extend(&upload);
    let (code, park) = dsp_guest(upload.len());
    let disc = root.join("dsp.iso");
    fs::write(
        &disc,
        common::fixture_with_data_address(root, &code, &data, DATA).iso,
    )
    .unwrap();
    let config = root.join("config.json");
    fs::write(&config, br#"{"core_hz":1000000}"#).unwrap();
    let config = config.to_str().unwrap().to_owned();
    let builds = policy_builds(root, &disc, &["--config", &config], &code, &[0, park]);
    for (name, dir) in &builds {
        let fast: &[&str] = if *name == "exact" {
            &[]
        } else {
            &["--fast=dsp", "--fast-dsp-quantum", "0.240"]
        };
        let (report, _) = run(dir, &disc, fast);
        assert_eq!(
            report["lr"], 42,
            "{name}: the DSP did not see the stored word"
        );
    }
}

/// Spec 05c §4, §4.1 and §8 item 8(f): in a multi-title site, a title with no hot region
/// under `profile` is built full and named at its build and in the closing summary of every
/// later site build with a profile; a title the profile names is built tiered; the site
/// holds no profile.
#[test]
fn play_tiers_site_builds_name_titles_built_without_tiers() {
    let guest = crossing_guest();
    let temp = Scratch::new();
    let root = temp.path();
    let fixture = fixture(root, &guest.code, &[]);
    let section: Vec<u8> = guest
        .code
        .iter()
        .flat_map(|word| word.to_be_bytes())
        .collect();
    let sha256 = alchemii_runtime::section_sha256(&section);
    let named = root.join("named.json");
    profile(
        &named,
        &serde_json::json!({"module": 0, "section": 0, "section_sha256": sha256}),
        &[0, guest.park],
    );
    let site = root.join("site");
    let build = |code: &[u8; 6], policy: Option<&str>, profile: Option<&Path>| -> String {
        let mut disc = fixture.iso.clone();
        disc[..6].copy_from_slice(code);
        let image = root.join(format!("{}.iso", std::str::from_utf8(code).unwrap()));
        fs::write(&image, &disc).unwrap();
        let mut command = common::alchemii();
        command
            .arg("build")
            .arg(&image)
            .args(["--target", "web", "--site"])
            .arg(&site)
            // The Rune shell bundle is its own build (web.rs, build_shell).
            .env("ALCHEMII_WEB_SHELL", "off")
            .arg("--storage")
            .arg(root.join("library"))
            .arg("--play");
        if let Some(policy) = policy {
            command.args(["--play-tiers", policy]);
        }
        if let Some(path) = profile {
            command.arg("--play-profile").arg(path);
        }
        let output = command.output().unwrap();
        let log = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{log}");
        log
    };
    let summary = |log: &str| -> String {
        log.lines()
            .find(|line| line.starts_with("play tiers: site summary: "))
            .unwrap_or_else(|| panic!("{log}"))
            .to_owned()
    };
    let first = build(b"PTSA00", Some("profile"), None);
    assert!(
        first.contains("this title is built as without --play-tiers"),
        "{first}"
    );
    assert!(!first.contains("play tiers: selected "), "{first}");
    assert!(
        summary(&first).ends_with("for want of a profile: PTSA00"),
        "{first}"
    );
    let second = build(b"PTSB00", Some("profile"), Some(&named));
    assert!(
        second.contains("play tiers: selected full: ")
            && !second.contains("play tiers: selected full: 0 regions"),
        "{second}"
    );
    assert!(
        summary(&second).ends_with("for want of a profile: PTSA00"),
        "{second}"
    );
    // §4.1: with no `--play-tiers` and no `--play-profile` a title is full by choice, so
    // nothing is said about a profile.
    let third = build(b"PTSC00", None, None);
    assert!(!third.contains("play tiers: "), "{third}");

    // (f) No file of the site holds the profile or anything derived from it.
    let mut pending = vec![site.clone()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            assert!(
                !name.contains("sampled") && !name.contains("play-tiers"),
                "{}",
                path.display()
            );
            let bytes = fs::read(&path).unwrap();
            assert!(
                !bytes
                    .windows(sha256.len())
                    .any(|window| window == sha256.as_bytes()),
                "{} holds the profile's section identity",
                path.display()
            );
        }
    }
}

/// Spec 05c §4.1 and §8 item 9 with the default in force: a web build with no `--play-tiers`
/// and a `--play-profile` that marks a region hot is the `--play-tiers profile` build, byte
/// for byte, with no notice; one that marks none gives the `full` build and the one-line
/// notice; without `--play-profile` it is the `full` build, also with a list in its cache;
/// an explicit `--play-tiers full` wins over a profile; native builds with no `--play-tiers`
/// are `full` with or without `--play-profile`, which every target accepts.
#[test]
fn play_tiers_web_default_is_full_without_a_given_profile() {
    let guest = crossing_guest();
    let temp = Scratch::new();
    let root = temp.path();
    let disc = root.join("crossing.iso");
    fs::write(&disc, fixture(root, &guest.code, &[]).iso).unwrap();
    let mut hot = guest.hot.clone();
    hot.push(guest.park);
    let hot_profile = root.join("hot.json");
    profile(&hot_profile, &section_template(&guest.code), &hot);
    let hot_profile = hot_profile.to_str().unwrap();
    let notice = "so this build is full";
    let notices = |log: &str| log.matches(notice).count();
    let module = |dir: &Path| fs::read(dir.join("alchemii-game.wasm")).unwrap();

    let (none, log) = build(
        &disc,
        &root.join("web-none"),
        &["--target", "web", "--play"],
    );
    assert!(!log.contains("play tiers: "), "{log}");
    let (full, log) = build(
        &disc,
        &root.join("web-full"),
        &["--target", "web", "--play", "--play-tiers", "full"],
    );
    assert_eq!(notices(&log), 0, "{log}");
    assert!(
        module(&none) == module(&full),
        "no profile: not the full module"
    );
    // A list in the web build's own cache does not change that.
    let cache = root.join("web-none/.alchemii-web-cache/.cache");
    fs::copy(hot_profile, cache.join("sampled-offsets.json")).unwrap();
    let (listed, log) = build(
        &disc,
        &root.join("web-none"),
        &["--target", "web", "--play"],
    );
    assert!(!log.contains("play tiers: "), "{log}");
    assert!(
        module(&listed) == module(&full),
        "a list in the cache: not the full module"
    );
    // A given profile that marks nothing hot.
    let empty = root.join("empty.json");
    fs::write(&empty, "[]").unwrap();
    let (unmarked, log) = build(
        &disc,
        &root.join("web-empty"),
        &[
            "--target",
            "web",
            "--play",
            "--play-profile",
            empty.to_str().unwrap(),
        ],
    );
    assert_eq!(notices(&log), 1, "{log}");
    assert!(module(&unmarked) == module(&full));

    let (default, log) = build(
        &disc,
        &root.join("web-default"),
        &["--target", "web", "--play", "--play-profile", hot_profile],
    );
    assert_eq!(notices(&log), 0, "{log}");
    assert!(
        log.contains("play tiers: policy profile (from --play-profile);"),
        "{log}"
    );
    let (explicit, log) = build(
        &disc,
        &root.join("web-profile"),
        &[
            "--target",
            "web",
            "--play",
            "--play-tiers",
            "profile",
            "--play-profile",
            hot_profile,
        ],
    );
    assert!(log.contains("play tiers: policy profile;"), "{log}");
    assert!(
        module(&default) == module(&explicit),
        "the default with a profile is not the profile module"
    );
    assert!(module(&default) != module(&full));
    // An explicit `full` wins over a profile.
    let (full_profile, log) = build(
        &disc,
        &root.join("web-full-profile"),
        &[
            "--target",
            "web",
            "--play",
            "--play-tiers",
            "full",
            "--play-profile",
            hot_profile,
        ],
    );
    assert!(!log.contains("play tiers: "), "{log}");
    assert!(module(&full_profile) != module(&default));

    // Native: no `--play-tiers` is `full`, and `--play-profile` alone is accepted and adds to
    // the list, as with `--play-tiers full`.
    let shard = |dir: &Path| common::module_text(dir, "shard000");
    let (native, log) = build(
        &disc,
        &root.join("native"),
        &["--play", "--play-profile", hot_profile],
    );
    assert!(!log.contains("play tiers: "), "{log}");
    let (native_full, _) = build(
        &disc,
        &root.join("native-full"),
        &[
            "--play",
            "--play-tiers",
            "full",
            "--play-profile",
            hot_profile,
        ],
    );
    assert!(shard(&native) == shard(&native_full));
    let (report, _) = run(&native, &disc, &["--play"]);
    assert_eq!(report["play_tiers"], "full");
    let (exact, log) = build(&disc, &root.join("exact"), &["--play-profile", hot_profile]);
    assert!(!log.contains("play tiers: "), "{log}");
    // The web full tier groups stack updates and still makes direct calls.
    // Check register state after the LR mismatch, CTR loop and depth exits
    // both with and without compact callees in the call chain.
    let (reference, _) = run(&exact, &disc, &[]);
    assert_ne!(reference["lr"], 0);
    let all_full = web_report(&full, &disc, 2_000_000);
    let mixed = web_report(&default, &disc, 2_000_000);
    for field in ["pc", "sp", "lr"] {
        assert_eq!(all_full[field], reference[field], "full {field}");
        assert_eq!(mixed[field], reference[field], "profile {field}");
    }
    assert_same_coverage(&all_full, &mixed, "web profile");
}
