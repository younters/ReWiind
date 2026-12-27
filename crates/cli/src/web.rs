use alchemii_disc::{Console, Disc, Metadata};
use alchemii_runtime::Config;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const ASSETS: &[(&str, &str)] = &[
    ("index.html", include_str!("../web/index.html")),
    ("page.mjs", include_str!("../web/page.mjs")),
    (
        "picture-filter.mjs",
        include_str!("../web/picture-filter.mjs"),
    ),
    (
        "field-schedule.mjs",
        include_str!("../web/field-schedule.mjs"),
    ),
    (
        "display-settings.mjs",
        include_str!("../web/display-settings.mjs"),
    ),
    ("disc-cache.mjs", include_str!("../web/disc-cache.mjs")),
    ("disc-range.mjs", include_str!("../web/disc-range.mjs")),
    ("disc-reader.mjs", include_str!("../web/disc-reader.mjs")),
    ("machine.mjs", include_str!("../web/machine.mjs")),
    ("warm-worker.mjs", include_str!("../web/warm-worker.mjs")),
    (
        "machine-worker.mjs",
        include_str!("../web/machine-worker.mjs"),
    ),
    (
        "audio-worklet.mjs",
        include_str!("../web/audio-worklet.mjs"),
    ),
    (
        "graphics-worker.mjs",
        include_str!("../web/graphics-worker.mjs"),
    ),
    (
        "graphics-ring.mjs",
        include_str!("../web/graphics-ring.mjs"),
    ),
    ("shared.mjs", include_str!("../web/shared.mjs")),
    (
        "pipeline-cache.mjs",
        include_str!("../web/pipeline-cache.mjs"),
    ),
    ("hid-ring.mjs", include_str!("../web/hid-ring.mjs")),
    ("gamepads.mjs", include_str!("../web/gamepads.mjs")),
    ("pointer.mjs", include_str!("../web/pointer.mjs")),
    ("motion.mjs", include_str!("../web/motion.mjs")),
    ("dsu-host.mjs", include_str!("../web/dsu-host.mjs")),
    ("phone-host.mjs", include_str!("../web/phone-host.mjs")),
    ("phone-link.mjs", include_str!("../web/phone-link.mjs")),
    ("handover.mjs", include_str!("../web/handover.mjs")),
    ("storage.mjs", include_str!("../web/storage.mjs")),
    ("states.mjs", include_str!("../web/states.mjs")),
    ("library.mjs", include_str!("../web/library.mjs")),
    ("shell.mjs", include_str!("../web/shell.mjs")),
    ("node-check.mjs", include_str!("../web/node-check.mjs")),
];
pub const FILES: &[&str] = &[
    "alchemii-game.wasm",
    "alchemii-game.wasm.br",
    "alchemii-game.wasm.gz",
    PLAY_MODULE,
    "alchemii-game-play.wasm.br",
    "alchemii-game-play.wasm.gz",
    "build.json",
    "page.mjs",
    "picture-filter.mjs",
    "field-schedule.mjs",
    "display-settings.mjs",
    "disc-cache.mjs",
    "disc-range.mjs",
    "disc-reader.mjs",
    "machine.mjs",
    "warm-worker.mjs",
    "machine-worker.mjs",
    "audio-worklet.mjs",
    "audio-stream.wasm",
    "graphics-worker.mjs",
    "graphics-ring.mjs",
    "graphics-bindings.js",
    "graphics-bindings_bg.wasm",
    "graphics-bindings_bg.wasm.br",
    "graphics-bindings_bg.wasm.gz",
    "pipeline-cache.mjs",
    "webgpu-imports.mjs",
    "shared.mjs",
    "hid-ring.mjs",
    "gamepads.mjs",
    "pointer.mjs",
    "motion.mjs",
    "dsu-host.mjs",
    "phone-host.mjs",
    "phone-link.mjs",
    "storage.mjs",
    "states.mjs",
    "handover.mjs",
    "library.mjs",
    "shell.mjs",
    "node-check.mjs",
    "index.html",
];
/// Files that earlier builds wrote. A rebuild accepts and removes them.
pub const RETIRED_FILES: &[&str] = &[
    "graphics-portable.js",
    "graphics-portable_bg.wasm",
    "graphics-portable_bg.wasm.br",
    "graphics-portable_bg.wasm.gz",
];

// Disc serving trusts only sites that other users cannot modify (06 §6.3).
// Apply the mask at creation, including intermediate directories such as titles/.
fn site_directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o755);
    builder.recursive(true).create(path)
}

// Earlier builds created group-writable directories and assets under umask 0002.
// Never follow a link or chmod an unrelated file just because it is in the site.
// Check ownership on the same descriptor we change.
#[cfg(unix)]
fn restrict_existing_site(root: &Path, multi_title: bool) -> io::Result<()> {
    use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags};
    use std::os::fd::OwnedFd;

    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let owner = rustix::process::geteuid().as_raw();
    let restrict = |file: &OwnedFd| -> io::Result<()> {
        let stat = fs::fstat(file)?;
        let mode = Mode::from_raw_mode(stat.st_mode as _);
        let shared = Mode::WGRP | Mode::WOTH;
        if FileType::from_raw_mode(stat.st_mode as _).is_file() && stat.st_nlink > 1 {
            return Ok(());
        }
        if stat.st_uid == owner && mode.intersects(shared) {
            fs::fchmod(file, mode - shared)?;
        }
        Ok(())
    };
    let site = fs::open(root, flags | OFlags::DIRECTORY, Mode::empty())?;
    restrict(&site)?;
    // A single-title output replaces all its files. A multi-title build
    // also retains the other titles, including their cached modules.
    if !multi_title {
        return Ok(());
    }
    let titles = match fs::openat(&site, "titles", flags | OFlags::DIRECTORY, Mode::empty()) {
        Ok(dir) => dir,
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    restrict(&titles)?;
    for entry in Dir::read_from(&titles)? {
        let entry = entry?;
        let key = entry.file_name();
        if key.to_bytes().len() != 64 || !key.to_bytes().iter().all(u8::is_ascii_hexdigit) {
            continue;
        }
        let stat = fs::statat(&titles, key, AtFlags::SYMLINK_NOFOLLOW)?;
        if !FileType::from_raw_mode(stat.st_mode as _).is_dir() {
            continue;
        }
        let dir = match fs::openat(&titles, key, flags | OFlags::DIRECTORY, Mode::empty()) {
            Ok(dir) => dir,
            Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR | rustix::io::Errno::NOENT) => {
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        restrict(&dir)?;
        for asset in Dir::read_from(&dir)? {
            let asset = asset?;
            let name = asset.file_name();
            if !name.to_str().is_ok_and(|name| FILES.contains(&name)) {
                continue;
            }
            let stat = fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
            if stat.st_uid == owner && FileType::from_raw_mode(stat.st_mode as _).is_file() {
                match fs::openat(&dir, name, flags, Mode::empty()) {
                    Ok(file) => restrict(&file)?,
                    Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOENT) => continue,
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
    Ok(())
}

// Copy bytes into a new file. fs::copy would propagate a writable cache entry's
// permissions, even when the current build has a stricter umask.
pub(crate) fn create_asset(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o644);
    options.write(true).create_new(true).open(path)
}

pub fn output_directory(out: &Path, cache: Option<&Path>) -> Result<PathBuf> {
    site_directory(out)?;
    for entry in fs::read_dir(out)? {
        let entry = entry?;
        if !entry.file_type()?.is_file()
            || !entry
                .file_name()
                .to_str()
                .is_some_and(|name| FILES.contains(&name) || RETIRED_FILES.contains(&name))
        {
            return Err(format!(
                "{} is not a web output directory. Choose an empty directory.",
                out.display()
            )
            .into());
        }
    }
    if let Some(cache) = cache {
        return Ok(cache.to_owned());
    }
    let out = out.canonicalize()?;
    #[cfg(unix)]
    restrict_existing_site(&out, false)?;
    Ok(out
        .parent()
        .ok_or("web output needs a parent directory")?
        .join(".alchemii-web-cache"))
}

pub fn prepare(path: &Path, disc: &Metadata, hash: [u8; 32], config: Config) -> Result<()> {
    let id = &disc.identity;
    let Config {
        profile,
        pvr,
        core_hz,
        bus_hz,
        cycles_per_instruction,
        pal,
    } = config;
    let mut source = format!(
        r#"
use alchemii_runtime::{{Config, Profile, desktop::DiscIdentity}};
const EXPECTED: DiscIdentity = DiscIdentity {{ identifier: {:?}, number: {}, revision: {}, dol_hash: {hash:?} }};
const CONFIG: Config = Config {{ profile: Profile::{profile:?}, pvr: {pvr}, core_hz: {core_hz}, bus_hz: {bus_hz}, cycles_per_instruction: {cycles_per_instruction}, pal: {pal} }};
"#,
        id.identifier, id.disc_number, id.revision,
    );
    source.push_str(include_str!("../web/entry.rs.txt"));
    source.push_str("\n#[global_allocator]\nstatic HEAP: alchemii_runtime::BrowserAllocator = alchemii_runtime::BrowserAllocator;\n"
    );
    fs::write(path.join("src/main.rs"), source)?;
    fs::create_dir_all(path.join("src/bin"))?;
    fs::write(
        path.join("src/bin/audio-stream.rs"),
        include_str!("../web/audio-entry.rs.txt"),
    )?;
    Ok(())
}

pub fn build_graphics(target: &Path, site: &Path) -> Result<()> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../Cargo.toml")
        .canonicalize()?;
    // Cargo can reuse a worker from a different checkout with the same relative
    // package paths. The worker must use the same render stream as this machine.
    let source = Sha256::digest(manifest.as_os_str().as_encoded_bytes());
    let source: String = source[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let target = target.join("alchemii-graphics").join(source);
    let mut cargo = Command::new("cargo");
    cargo.args(["build", "--locked", "--release"]);
    if let Some(jobs) = crate::pipeline::cargo_jobs() {
        cargo.arg("--jobs").arg(jobs.to_string());
    }
    let status = cargo
        .args(["--target", "wasm32-unknown-unknown"])
        .args(["-p", "alchemii-webgpu", "--bin", "alchemii-graphics-worker"])
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target-dir")
        .arg(&target)
        .env(
            "CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS",
            "-C target-feature=+simd128,+bulk-memory",
        )
        .status()?;
    if !status.success() {
        return Err(format!("WebGPU worker Cargo build failed with {status}").into());
    }
    fs::write(
        site.join("graphics-bindings.js"),
        include_str!("../web/graphics-bindings.mjs"),
    )?;
    fs::write(
        site.join("webgpu-imports.mjs"),
        include_str!("../web/webgpu-imports.mjs"),
    )?;
    fs::copy(
        target.join("wasm32-unknown-unknown/release/alchemii-graphics-worker.wasm"),
        site.join("graphics-bindings_bg.wasm"),
    )?;
    Ok(())
}

pub(crate) fn disc_scope(identity: &alchemii_disc::Identity, hash: &[u8; 32]) -> String {
    let executable_digest: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{executable_digest}",
        identity.identifier, identity.disc_number, identity.revision
    )
}

pub fn package(
    path: &Path,
    disc: &Metadata,
    dol_hash: [u8; 32],
    pal: bool,
    fast_float: bool,
    play: bool,
) -> Result<()> {
    for (name, contents) in ASSETS {
        fs::write(path.join(name), contents)?;
    }
    let identity = &disc.identity;
    let scope = disc_scope(identity, &dol_hash);
    let graphics = fs::read(path.join("graphics-bindings_bg.wasm"))
        .ok()
        .map(|bytes| {
            Sha256::digest(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        });
    let bytes = fs::read(path.join("alchemii-game.wasm"))?;
    let module: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    fs::write(
        path.join("build.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "id": identity.identifier,
            "discNumber": identity.disc_number,
            "revision": identity.revision,
            "console": identity.console,
            "channel": identity.identifier.len() == 16,
            "scope": scope,
            "module": module,
            "gpu": graphics.is_some(),
            "pal": pal,
            "fastFloat": fast_float,
            "play": play,
            "graphics": graphics,
        }))?,
    )?;

    for name in ["alchemii-game.wasm", "graphics-bindings_bg.wasm"] {
        if path.join(name).is_file() {
            compress(path, name)?;
        }
    }
    Ok(())
}

fn compress(path: &Path, name: &str) -> Result<()> {
    for (tool, args, suffix) in [
        ("brotli", &["-q", "6", "-c"][..], "br"),
        ("gzip", &["-n", "-6", "-c"][..], "gz"),
    ] {
        let output = path.join(format!("{name}.{suffix}"));
        let status = Command::new(tool)
            .args(args)
            .arg(name)
            .current_dir(path)
            .stdout(Stdio::from(fs::File::create(&output)?))
            .status();
        match status {
            Ok(status) if status.success() => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::remove_file(output)?;
                eprintln!("{tool} unavailable. The web build can serve uncompressed wasm.");
            }
            Ok(status) => return Err(format!("{tool} failed with {status}").into()),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
pub(crate) struct SiteTitle {
    pub(crate) key: String,
    pub(crate) code: String,
    title: Option<String>,
    platform: String,
}

impl SiteTitle {
    pub(crate) fn disc_title(&self) -> bool {
        matches!(self.platform.as_str(), "GameCube" | "Wii disc")
    }
}

pub(crate) const SITE_FILES: &[&str] = &[
    "index.html",
    "site.json",
    "home.mjs",
    "handover.mjs",
    "states.mjs",
    "display-settings.mjs",
    "library.mjs",
    "gamepads.mjs",
    "pointer.mjs",
    "phone-host.mjs",
    "phone-link.mjs",
    "dsu-host.mjs",
];
/// The site's Rune shell bundle (docs/rune-gui-rust.md, slice 6): `shell/` holds what Rune's
/// `scripts/web-build.sh` writes (`app.js`, `app_bg.wasm`, `snippets/…`, fonts).
pub(crate) const SHELL_DIRECTORY: &str = "shell";
pub(crate) const PLAY_MODULE: &str = "alchemii-game-play.wasm";

/// Appends one title to a static site (spec 07 section 4).
pub(crate) fn build_site(
    site: &Path,
    input: &Path,
    options: &crate::pipeline::Options,
    tiers: &crate::tiers::TierOptions,
    policy: crate::pipeline::BuildPolicy,
) -> Result<PathBuf> {
    site_directory(site)?;
    let site = site.canonicalize()?;
    let cache = site
        .parent()
        .ok_or("the site needs a parent directory")?
        .join(".alchemii-web-cache");
    crate::pipeline::private_directory(&cache)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.join(".site.lock"))?;
    lock.lock()?;
    for entry in fs::read_dir(&site)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if !entry.file_name().to_str().is_some_and(|name| {
            (name == "titles" || name == SHELL_DIRECTORY) && file_type.is_dir()
                || SITE_FILES.contains(&name) && file_type.is_file()
        }) {
            return Err(format!("{} is not a multi-title site directory", site.display()).into());
        }
    }
    if site.join("index.html").exists() && !site.join("site.json").is_file() {
        return Err("choose a separate directory for the multi-title site".into());
    }

    #[cfg(unix)]
    restrict_existing_site(&site, true)?;
    let disc = Disc::open(input)?;
    let identity = &disc.identity;
    let digest = Sha256::digest(serde_json::to_vec(identity)?);
    let key = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let (title, platform) = if let Some(wad) = &disc.channel {
        (Some(wad.title), "Wii channel")
    } else if identity.console == Console::Wii {
        (
            Some(alchemii_runtime::desktop::disc_title(&disc)),
            "Wii disc",
        )
    } else {
        (None, "GameCube")
    };
    let entry = SiteTitle {
        key,
        code: crate::library::code(&disc),
        title: title.map(|title| format!("{title:016x}")),
        platform: platform.to_owned(),
    };
    drop(disc);

    let title_root = site.join("titles").join(&entry.key);
    if fs::symlink_metadata(&title_root).is_ok_and(|metadata| !metadata.is_dir()) {
        return Err("site title entry is not a directory".into());
    }
    let mut exact = options.clone();
    exact.fast_float = false;
    exact.play_codegen = false;
    // The two variants share one title page and disc identity. Build the optional variant
    // outside the served tree before replacing the title's default build.
    let play = options
        .play_codegen
        .then(|| -> Result<_> {
            let staging = crate::pipeline::Temporary::new(&cache, "play")?;
            crate::pipeline::build(
                input,
                &staging.0,
                "web",
                options,
                tiers,
                policy,
                Some(&cache),
            )?;
            Ok(staging)
        })
        .transpose()?;
    let page = crate::pipeline::build(
        input,
        &title_root,
        "web",
        &exact,
        &crate::tiers::TierOptions::default(),
        policy,
        Some(&cache),
    )?;
    // Publish the rewritten manifest and home assets atomically, with the
    // same permissions as the modules staged by the pipeline.
    let staging = crate::pipeline::Temporary::new(&cache, "metadata")?;
    let write = |path: &Path, bytes: &[u8]| -> io::Result<()> {
        use std::io::Write as _;
        let pending = staging.0.join("asset");
        let mut file = create_asset(&pending)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(pending, path)
    };
    let manifest = title_root.join("build.json");
    let mut build: serde_json::Value = serde_json::from_slice(&fs::read(&manifest)?)?;
    if let Some(play) = play {
        let variant: serde_json::Value =
            serde_json::from_slice(&fs::read(play.0.join("build.json"))?)?;
        build["playModule"] = variant["module"].clone();
        for suffix in ["", ".br", ".gz"] {
            let source = play.0.join(format!("alchemii-game.wasm{suffix}"));
            if source.is_file() {
                fs::rename(source, title_root.join(format!("{PLAY_MODULE}{suffix}")))?;
            }
        }
    }
    // Spec 05c §4: a title whose Play variant was built full for want of a profile is named
    // in the closing summary of every later site build under a profile policy or the web
    // default (§4.1).
    if tiers.fell_back.get() {
        build[TIERS_FALLBACK] = true.into();
    }
    build["site"] = true.into();
    build["handle"] = entry.key.clone().into();
    build["title"] = serde_json::to_value(&entry.title)?;
    build["channel"] = (entry.platform == "Wii channel").into();
    write(&manifest, &serde_json::to_vec_pretty(&build)?)?;

    let catalog = site.join("site.json");
    let mut titles: Vec<SiteTitle> = match fs::read(&catalog) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    let old_play_key = format!("{}-fast-float", entry.key);
    titles.retain(|title| title.key != entry.key && title.key != old_play_key);
    titles.push(entry);
    titles.sort_by(|a, b| a.code.cmp(&b.code).then(a.key.cmp(&b.key)));
    write(&catalog, &serde_json::to_vec_pretty(&titles)?)?;
    for (name, content) in [
        ("index.html", include_str!("../web/home.html")),
        ("home.mjs", include_str!("../web/home.mjs")),
        (
            "display-settings.mjs",
            include_str!("../web/display-settings.mjs"),
        ),
        ("handover.mjs", include_str!("../web/handover.mjs")),
        ("states.mjs", include_str!("../web/states.mjs")),
        ("library.mjs", include_str!("../web/library.mjs")),
        ("gamepads.mjs", include_str!("../web/gamepads.mjs")),
        ("pointer.mjs", include_str!("../web/pointer.mjs")),
        ("phone-host.mjs", include_str!("../web/phone-host.mjs")),
        ("phone-link.mjs", include_str!("../web/phone-link.mjs")),
        ("dsu-host.mjs", include_str!("../web/dsu-host.mjs")),
    ] {
        write(&site.join(name), content.as_bytes())?;
    }
    if let Err(error) = build_shell(&site, &cache) {
        eprintln!(
            "Rune shell: {error}. The site keeps the game-only pages and the plain library list."
        );
    }
    if options.play_codegen && tiers.policy(true).needs_profile() {
        let mut untiered = Vec::new();
        for title in &titles {
            let manifest = site.join("titles").join(&title.key).join("build.json");
            let fell_back = fs::read(&manifest)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .is_some_and(|build| build[TIERS_FALLBACK] == true);
            if fell_back {
                untiered.push(title.code.clone());
            }
        }
        eprintln!(
            "play tiers: site summary: Play v2 titles built full for want of a profile: {}",
            if untiered.is_empty() {
                "none".to_owned()
            } else {
                untiered.join(", ")
            }
        );
    }
    Ok(page)
}

/// Builds the Rune shell's browser bundle with Rune's own `scripts/web-build.sh` (the pinned
/// checkout's, found through `cargo metadata`) and publishes it as the site's `shell/`.
/// `ALCHEMII_WEB_SHELL=off` skips it. The bundle needs this source tree and the
/// `wasm-bindgen` CLI that matches the lockfile; without them the site works as before.
fn build_shell(site: &Path, cache: &Path) -> Result<()> {
    if std::env::var("ALCHEMII_WEB_SHELL").is_ok_and(|value| value == "off") {
        return Ok(());
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .ok_or("no source tree")?;
    if !root.join("crates/gui-rune-web/Cargo.toml").is_file() {
        return Err(format!("no source tree at {}", root.display()).into());
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let metadata = Command::new(&cargo)
        .args(["metadata", "--format-version", "1", "--filter-platform"])
        .arg("wasm32-unknown-unknown")
        .current_dir(root)
        .stderr(Stdio::inherit())
        .output()?;
    if !metadata.status.success() {
        return Err("cargo metadata failed".into());
    }
    let metadata: serde_json::Value = serde_json::from_slice(&metadata.stdout)?;
    let rune = metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|package| package["name"] == "rune")
        .and_then(|package| package["manifest_path"].as_str())
        .ok_or("the Rune checkout is missing from cargo metadata")?;
    // <checkout>/crates/rune/Cargo.toml → <checkout>/scripts/web-build.sh
    let script = Path::new(rune)
        .ancestors()
        .nth(3)
        .map(|checkout| checkout.join("scripts/web-build.sh"))
        .filter(|script| script.is_file())
        .ok_or("Rune's scripts/web-build.sh is missing")?;
    let staging = crate::pipeline::Temporary::new(cache, "shell")?;
    let out = staging.0.join(SHELL_DIRECTORY);
    let mut build = Command::new("bash");
    build
        .arg(&script)
        .args(["alchemii-gui-rune-web", "--no-html", "--out"])
        .arg(&out)
        .current_dir(root)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    if std::env::var_os("CARGO_TARGET_DIR").is_none() {
        build.env("CARGO_TARGET_DIR", cache.join("shell-target"));
    }
    eprintln!("Rune shell: building the browser bundle");
    let status = build.status()?;
    if !status.success() {
        return Err(format!("web-build.sh failed with {status}").into());
    }
    if !out.join("app.js").is_file() || !out.join("app_bg.wasm").is_file() {
        return Err("web-build.sh wrote no app.js and app_bg.wasm".into());
    }
    // The server picks a compressed sibling when the browser accepts one, as for the games.
    compress(&out, "app_bg.wasm")?;
    // Publish by rename: the old bundle goes aside first, so a page never sees half of each.
    let published = site.join(SHELL_DIRECTORY);
    let old = staging.0.join("old");
    if published.exists() {
        fs::rename(&published, &old)?;
    }
    fs::rename(&out, &published)?;
    #[cfg(unix)]
    restrict_tree(&published)?;
    Ok(())
}

/// The bundle's files as the site's (06 §6.3): nothing writable by group or others.
#[cfg(unix)]
fn restrict_tree(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(io::Error::other("the shell bundle holds a link"));
    }
    let mode = metadata.permissions().mode() & !0o022;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            restrict_tree(&entry?.path())?;
        }
    }
    Ok(())
}

/// The title manifest's mark of a Play variant built full for want of a profile.
const TIERS_FALLBACK: &str = "playTiersFallback";
