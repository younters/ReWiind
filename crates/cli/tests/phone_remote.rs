#![cfg(feature = "phone")]
#![cfg_attr(test, allow(clippy::unwrap_used))]

//! Phone remotes end to end (spec 06b section 6): `alchemii serve --phone`, a title page and the
//! phone page in headless Chromium, connected over WebRTC.
use std::{path::Path, process::Command};

#[test]
fn phone_controls_a_title_page_over_a_direct_channel() {
    let chromium = std::env::var("ALCHEMII_CHROME")
        .unwrap_or_else(|_| "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into());
    if Command::new("node").arg("--version").output().is_err() || !Path::new(&chromium).exists() {
        eprintln!("Phone remote check skipped: Node or Chromium is unavailable");
        return;
    }
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let site = tempfile_dir();
    // A title page without a game: the phone card, input block and channels need no machine.
    for entry in std::fs::read_dir(manifest.join("web")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        if name == "index.html" || name.ends_with(".mjs") {
            std::fs::copy(&path, site.join(name)).unwrap();
        }
    }
    std::fs::write(
        site.join("build.json"),
        r#"{"id":"TEST01","console":"Wii","title":"Test title"}"#,
    )
    .unwrap();
    let output = Command::new("node")
        .arg(manifest.join("tests/web/phone-check.mjs"))
        .arg(env!("CARGO_BIN_EXE_alchemii"))
        .arg(&site)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&site);
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn tempfile_dir() -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("alchemii-phone-site-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}
