use std::{env, path::PathBuf, process::Command};

/// The commit a recording of play names (`desktop/play_record.rs`).
fn revision() {
    let git = |args: &[&str]| -> Option<String> {
        let output = Command::new("git").args(args).output().ok()?;
        let text = String::from_utf8(output.stdout).ok()?;
        (output.status.success() && !text.trim().is_empty()).then(|| text.trim().to_owned())
    };
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]) {
        println!("cargo:rerun-if-changed={log}");
    }
    if let Some(revision) = git(&["rev-parse", "--short=12", "HEAD"]) {
        println!("cargo:rustc-env=ALCHEMII_REVISION={revision}");
    }
}

fn main() {
    if env::var_os("CARGO_FEATURE_DEV_RECORD").is_some() {
        revision();
    }
    let source = "src/desktop/macos.m";
    println!("cargo:rerun-if-changed={source}");
    if env::var_os("CARGO_FEATURE_WINDOW_SHELL").is_none()
        || env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos")
    {
        return;
    }
    let target = env::var("TARGET").expect("Cargo sets TARGET");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let object = out.join("bluetooth.o");
    let archive = out.join("libalchemii_bluetooth.a");
    let status = Command::new("xcrun")
        .args([
            "--sdk",
            "macosx",
            "clang",
            "-target",
            &target,
            "-fobjc-arc",
            "-Werror",
            "-c",
            source,
            "-o",
        ])
        .arg(&object)
        .status()
        .expect("run the installed macOS compiler");
    assert!(status.success(), "compile the macOS Bluetooth bridge");
    let status = Command::new("xcrun")
        .args(["--sdk", "macosx", "ar", "crs"])
        .arg(archive)
        .arg(object)
        .status()
        .expect("run the installed macOS archiver");
    assert!(status.success(), "archive the macOS Bluetooth bridge");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=alchemii_bluetooth");
    for framework in ["Foundation", "IOBluetooth"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
