#![cfg_attr(test, allow(clippy::unwrap_used))]

#[allow(dead_code)]
mod common;

use common::{ENTRY, Scratch, d, fixture_with_data_address, load_word, mtspr, x};
use std::{
    collections::HashSet,
    fs::{self, File},
    path::Path,
    process::Command,
    thread,
    time::Duration,
};

const FUNCTIONS: usize = 30_000;
const SLOTS: usize = 50;
const ITERATIONS: u32 = 1_000_000;

fn next(seed: &mut u32) -> u32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    *seed
}

fn conditional_branch(from: usize, to: usize, options: u32, condition: u32) -> u32 {
    0x4000_0000 | options << 21 | condition << 16 | ((to as i32 - from as i32) * 4) as u32 & 0xfffc
}

fn program(payload_offset: u32) -> Vec<u32> {
    let mut code = Vec::new();
    common::disc_read(&mut code, payload_offset, 0x0100_1000, 32);
    load_word(&mut code, 4, 0x8100_1000);
    code.push(d(34, 3, 4, 0));
    load_word(&mut code, 8, ITERATIONS);
    code.push(mtspr(8, 9));
    let dispatch = code.len();
    code.extend([
        d(11, 0, 3, i32::from(b'a')),
        0,
        d(11, 0, 3, i32::from(b'm')),
        0,
    ]);
    let indirect = code.len();
    load_word(&mut code, 8, ENTRY + (indirect as u32 + 3) * 4);
    code.push(mtspr(8, 8));
    code.extend([d(14, 6, 6, 1), 0x4e00_0020]); // bdnzlr
    code.push(0);
    let indirect_exit = code.len() - 1;

    let arithmetic = code.len();
    code.extend([
        d(14, 6, 6, 1),
        d(7, 7, 6, 3),
        d(26, 7, 6, 73),
        d(14, 6, 6, -1),
    ]);
    code.push(conditional_branch(code.len(), arithmetic, 16, 0));
    code.push(0);
    let arithmetic_exit = code.len() - 1;

    let memory = code.len();
    code.extend([d(32, 6, 4, 4), d(14, 6, 6, 1), d(36, 6, 4, 4)]);
    code.push(conditional_branch(code.len(), memory, 16, 0));
    let halt = code.len();
    code.extend([d(14, 3, 0, 0), 0x4400_0002]);

    code[dispatch + 1] = conditional_branch(dispatch + 1, arithmetic, 12, 2);
    code[dispatch + 3] = conditional_branch(dispatch + 3, memory, 12, 2);
    code[indirect_exit] = common::branch(indirect_exit, halt, false);
    code[arithmetic_exit] = common::branch(arithmetic_exit, halt, false);
    assert!(code.len() < SLOTS);
    code.resize(SLOTS, 0); // Data past the halt is deliberately undiscovered in normal programs.
    let mut seed = 0x2937_5ab1;
    let templates: Vec<Vec<u32>> = (0..32)
        .map(|_| {
            let mut code: Vec<u32> = (0..SLOTS - 1)
                .map(|_| {
                    let word = next(&mut seed);
                    match word >> 30 {
                        0 => d(14, 7, 7, word as i16 as i32),
                        1 => d(26, 7, 7, word as i16 as i32),
                        2 => d(7, 7, 7, word as i16 as i32),
                        _ => x(7, 7, 8, 266, false),
                    }
                })
                .collect();
            code.push(0x4e80_0020);
            code
        })
        .collect();
    for _ in 1..FUNCTIONS {
        let which = next(&mut seed) >> 27;
        code.extend_from_slice(&templates[which as usize]);
    }
    assert_eq!(code.len(), FUNCTIONS * SLOTS);
    code
}

fn process_tree_rss(pid: u32) -> u64 {
    let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,ppid=,rss="])
        .output()
    else {
        return 0;
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let rows: Vec<_> = stdout
        .lines()
        .filter_map(|line| {
            let mut row = line.split_whitespace();
            Some((
                row.next()?.parse::<u32>().ok()?,
                row.next()?.parse::<u32>().ok()?,
                row.next()?.parse::<u64>().ok()?,
            ))
        })
        .collect();
    let mut parents = HashSet::from([pid]);
    loop {
        let old = parents.len();
        for &(child, parent, _) in &rows {
            if parents.contains(&parent) {
                parents.insert(child);
            }
        }
        if parents.len() == old {
            break;
        }
    }
    rows.iter()
        .filter(|(child, _, _)| parents.contains(child))
        .map(|(_, _, kib)| kib * 1024)
        .sum()
}

fn measure_build(root: &Path, disc: &Path, out: &Path) {
    let log = root.join("build-stages.log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_alchemii"))
        .arg("build")
        .arg(disc)
        .arg("--out")
        .arg(out)
        .arg("--storage")
        .arg(out.with_extension("library"))
        .stderr(File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let mut peak = 0;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        peak = peak.max(process_tree_rss(child.id()));
        thread::sleep(Duration::from_millis(40));
    };
    let log = fs::read_to_string(log).unwrap();
    assert!(status.success(), "{log}");
    for (label, budget) in [("stages 1–4: ", 120.0), ("stage 5: ", 480.0)] {
        let seconds = log
            .lines()
            .filter_map(|line| {
                line.strip_prefix(label)?
                    .strip_suffix('s')?
                    .parse::<f64>()
                    .ok()
            })
            .next()
            .unwrap_or_else(|| panic!("missing timing {label}\n{log}"));
        println!("{label}{seconds:.3}s");
        assert!(seconds < budget, "{label}{seconds:.3}s exceeded {budget}s");
    }
    println!("sampled peak RSS across CLI + Cargo process tree: {peak} bytes");
    assert!((1..5_000_000_000).contains(&peak));
}

#[test]
#[ignore = "local stress fixture and performance measurements"]
fn stress_and_workload_budgets() {
    let root = Scratch::new();
    let output = root.path().join("output");
    let disc = root.path().join("disc.iso");
    let function_table: Vec<u8> = (0..FUNCTIONS)
        .flat_map(|i| (ENTRY + (i * SLOTS * 4) as u32).to_be_bytes())
        .collect();
    let probe = fixture_with_data_address(root.path(), &program(0), &function_table, 0x8070_0000);
    let mut fixture = fixture_with_data_address(
        root.path(),
        &program(probe.payload_offset as u32),
        &function_table,
        0x8070_0000,
    );
    drop(probe);
    measure_build(root.path(), &disc, &output);

    for (selector, name, loop_instructions) in [
        (b'a', "arithmetic", 5),
        (b'm', "memory", 4),
        (b'i', "indirect branch", 2),
    ] {
        fixture.iso.resize(fixture.payload_offset + 32, 0);
        fixture.iso[fixture.payload_offset] = selector;
        fs::write(&disc, &fixture.iso).unwrap();
        let run = Command::new(output.join("alchemii-game"))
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
        let field = |name: &str| {
            stdout
                .split_whitespace()
                .find_map(|part| part.strip_prefix(name))
                .unwrap()
        };
        assert_eq!(field("result="), "0");
        let translated: u64 = field("translated=").parse().unwrap();
        let fallback: u64 = field("fallback=").parse().unwrap();
        let seconds: f64 = field("guest_seconds=").parse().unwrap();
        let total = translated + fallback;
        assert!(
            total >= u64::from(ITERATIONS) * loop_instructions,
            "{stdout}"
        );
        let speed = total as f64 / seconds;
        let percent = 100.0 * fallback as f64 / total as f64;
        println!(
            "{name}: {total} instructions, {seconds:.6}s, {speed:.0} instructions/s, {percent:.3}% fallback"
        );
    }
}
