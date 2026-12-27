//! The browser's mirror of the port resolver (`crates/cli/web/gamepads.mjs`) resolves the
//! shared vectors as `alchemii_gui::ports::resolve` does (spec 06d §6).
#![allow(clippy::unwrap_used)]

use std::{path::Path, process::Command};

#[test]
fn browser_resolver_matches_the_shared_vectors() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("browser resolver check skipped: Node is unavailable");
        return;
    }
    let check = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ports-check.mjs");
    let output = Command::new("node").arg(check).output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
