//! Local title catalog (spec 07 section 1).

use alchemii_disc::{Console, Disc, Identity};
use alchemii_runtime::game_library::{Refused, check_version};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum Platform {
    GameCube,
    Wii,
    Channel,
}

impl Platform {
    pub fn label(self) -> &'static str {
        match self {
            Self::GameCube => "GameCube",
            Self::Wii => "Wii disc",
            Self::Channel => "Wii channel",
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Entry {
    pub code: String,
    pub identity: Identity,
    pub title: Option<u64>,
    pub platform: Platform,
    pub source: PathBuf,
    pub executable: PathBuf,
    pub target: String,
    pub built: SystemTime,
    #[serde(default)]
    pub last_played: Option<SystemTime>,
    #[serde(default)]
    pub window: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fast_float: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub play_v2: bool,
    #[serde(default)]
    pub banner: alchemii_disc::banner::Banner,
    artifact_modified: Option<SystemTime>,
    artifact_size: u64,
    #[serde(default)]
    superseded: bool,
    /// The alchemii version that built it; empty for builds from before it was recorded.
    #[serde(default)]
    pub alchemii: String,
    /// The native host that runs `executable`, a game module (docs/wasm-host-abi.md).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<PathBuf>,
    /// The interface version of a game library, which this app plays itself (spec 01b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<u32>,
    /// What compiled a game library. Only information: a library plays whichever it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compiled: Option<crate::pipeline::Compiled>,
    /// It ignores settings it doesn't know; an older build gets `STRICT_SETTINGS` only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open_settings: bool,
    /// For a channel, a digest of everything in it (`contents`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contents: Option<String>,
}

/// Every setting that builds without `open_settings` accept: they refuse to start with any
/// other key in the configuration file. This list never grows.
#[cfg(feature = "gui")]
const STRICT_SETTINGS: &[&str] = &[
    "automatic_pointer_calibration",
    "pointer_calibrations",
    "pvr",
    "cycles_per_instruction",
    "bus_hz",
    "core_hz",
    "pal",
    "window",
    "gpu",
    "renderer",
    "scale",
    "anisotropy",
    "msaa",
    "texture_pack",
    "texture_dump",
    "disc_cache_mib",
    "disc_in_ram",
    "volume",
    "mute",
    "region",
    "language",
    "widescreen",
    "display_widescreen",
    "widescreen_hud",
    "display_filter",
    "sharpness",
    "vsync",
    "frame_pacing",
    "hardware",
    "boot_rom",
    "storage",
    "dsp_irom",
    "dsp_coefficients",
    "dsp_silent",
    "fast",
    "play",
    "fast_dsp_quantum",
    "real_remotes",
    "remote_orientation",
    "swing_strength",
    "keyboard",
    "controller",
    "controller_slots",
    "dsu_servers",
];

/// The settings a build without `open_settings` can read. New controller preferences
/// such as `home_button` are kept in the launcher configuration.
#[cfg(feature = "gui")]
pub(crate) fn strict_settings(settings: &serde_json::Value) -> serde_json::Value {
    let mut kept = settings.clone();
    if let Some(object) = kept.as_object_mut() {
        object.retain(|key, _| STRICT_SETTINGS.contains(&key.as_str()));
    }
    kept
}

/// The version recorded with each build: a build from another version is rebuilt.
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// One game across builds: the disc code and disc number.
#[cfg(feature = "gui")]
pub(crate) fn group_key(identity: &Identity) -> String {
    format!("{}:{}", identity.identifier, identity.disc_number)
}

impl Entry {
    pub fn name(&self) -> String {
        if !self.banner.default.name.is_empty() {
            return self.banner.default.name.clone();
        }
        self.fallback_name()
    }

    pub fn fallback_name(&self) -> String {
        self.source.file_name().map_or_else(
            || self.code.clone(),
            |name| format!("{} · {}", self.code, name.to_string_lossy()),
        )
    }

    /// What to call the game in a sentence: its short banner name on one line.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub fn short_name(&self) -> String {
        let name = &self.banner.text(Some(1)).name;
        if name.trim().is_empty() {
            return self.fallback_name();
        }
        name.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    pub fn unavailable(&self) -> Option<&'static str> {
        if !self.source.exists() {
            return Some("source missing");
        }
        let Ok(artifact) = self.executable.metadata() else {
            return Some("build output missing");
        };
        if self.host.as_ref().is_some_and(|host| !host.is_file()) {
            return Some("wasm host missing");
        }
        if self.superseded
            || !artifact.is_file()
            || artifact.len() != self.artifact_size
            || artifact.modified().ok() != self.artifact_modified
        {
            return Some("build output replaced");
        }
        None
    }

    /// A channel's build, playing the copy installed in the storage area at `root` once the file
    /// it was built from is gone. Only when that copy is the same in every byte; a build from
    /// before `contents` was recorded can't tell. None in any other case.
    pub fn installed_copy(self, root: &Path) -> Option<Self> {
        let source = alchemii_disc::installed::title_record(root, self.title?);
        if self.contents.is_none() || self.source.exists() || !source.is_file() {
            return None;
        }
        // It checks the contents by their digests.
        let disc = Disc::open(&source)
            .inspect_err(|error| eprintln!("{}: {error}", source.display()))
            .ok()?;
        (contents(&disc) == self.contents).then_some(Self { source, ..self })
    }

    /// Why this app cannot play a game library.
    pub fn refused(&self) -> Option<Refused> {
        check_version(self.interface?).err()
    }

    /// A build the home menu plays: a working play-mode desktop build. A game library plays
    /// in every app with its interface, a standalone build only from this version.
    pub fn ready(&self, host: &str) -> bool {
        let current = match self.interface {
            Some(_) => self.refused().is_none(),
            None => self.alchemii.is_empty() || self.alchemii == VERSION,
        };
        self.target == host
            && self.window
            && self.play_v2
            && current
            && self.unavailable().is_none()
    }
}

pub(crate) fn code(disc: &Disc) -> String {
    let bytes = &disc.boot[..4];
    if disc.channel.is_some() && bytes.iter().all(u8::is_ascii_alphanumeric) {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    disc.identity.identifier.clone()
}

/// What tells one version of a channel from any other: its title, its title version and the
/// digest of each content, which its package or its installed copy was checked against.
fn contents(disc: &Disc) -> Option<String> {
    let wad = disc.channel.as_ref()?;
    let mut digest = Sha256::new();
    digest.update(wad.title.to_be_bytes());
    digest.update(wad.version().to_be_bytes());
    for content in &wad.contents {
        digest.update(content.id.to_be_bytes());
        digest.update(content.index.to_be_bytes());
        digest.update(content.sha1);
    }
    let digest = digest.finalize();
    Some(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// A disc's code, platform and banner, as the library records them.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub(crate) fn describe(
    disc: &mut Disc,
    language: Option<u8>,
) -> (String, Platform, alchemii_disc::banner::Banner) {
    let platform = if disc.channel.is_some() {
        Platform::Channel
    } else if disc.identity.console == Console::Wii {
        Platform::Wii
    } else {
        Platform::GameCube
    };
    let banner = alchemii_disc::banner::read(disc, language).unwrap_or_default();
    (code(disc), platform, banner)
}

/// What to call the installed title that `record` stands for, by its banner.
#[cfg(feature = "gui")]
pub(crate) fn installed_name(record: &Path) -> Option<String> {
    let (_, _, banner) = describe(&mut Disc::open(record).ok()?, None);
    let name = &banner.text(Some(1)).name;
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then_some(name)
}

pub(crate) fn register(
    root: &Path,
    input: &Path,
    executable: &Path,
    target: &str,
    options: &crate::pipeline::Options,
    host: Option<&Path>,
    interface: Option<u32>,
) -> Result<()> {
    let mut disc = Disc::open(input)?;
    let (platform, title) = if let Some(wad) = &disc.channel {
        (Platform::Channel, Some(wad.title))
    } else if disc.identity.console == Console::Wii {
        (
            Platform::Wii,
            Some(alchemii_runtime::desktop::disc_title(&disc)),
        )
    } else {
        (Platform::GameCube, None)
    };
    let artifact = executable.metadata()?;
    let mut entry = Entry {
        code: code(&disc),
        identity: disc.identity.clone(),
        title,
        platform,
        source: input.canonicalize()?,
        executable: executable.canonicalize()?,
        target: target.to_owned(),
        built: SystemTime::now(),
        last_played: None,
        window: options.window,
        fast_float: options.fast_float,
        play_v2: options.play_codegen,
        banner: alchemii_disc::banner::read(&mut disc, options.language()).unwrap_or_default(),
        artifact_modified: artifact.modified().ok(),
        artifact_size: artifact.len(),
        superseded: false,
        alchemii: VERSION.to_owned(),
        host: host.map(Path::canonicalize).transpose()?,
        interface,
        compiled: interface.and_then(|_| crate::pipeline::Compiled::beside(executable)),
        open_settings: true,
        contents: contents(&disc),
    };
    edit(root, |entries| {
        if let Some(index) = entries.iter().position(|old| old.key() == entry.key()) {
            entry.last_played = entries.remove(index).last_played;
        }
        for old in entries
            .iter_mut()
            .filter(|old| old.executable == entry.executable)
        {
            old.superseded = true;
        }
        entries.push(entry);
        Ok(())
    })
}

/// Drops entries whose executable is gone (nothing to play) and re-reads banners an older
/// version decoded wrongly.
#[cfg(feature = "gui")]
pub(crate) fn prune(root: &Path) -> Result<()> {
    let entries = read(root)?;
    let stale = |entry: &Entry| {
        !entry.executable.exists()
            || [&entry.banner.default, entry.banner.text(Some(1))]
                .iter()
                .any(|text| text.name.contains('\u{fffd}') || text.full_name.contains('\u{fffd}'))
    };
    if !entries.iter().any(stale) {
        return Ok(());
    }
    edit(root, |entries| {
        entries.retain(|entry| entry.executable.exists());
        for entry in entries.iter_mut().filter(|entry| stale(entry)) {
            if let Ok(mut disc) = Disc::open(&entry.source)
                && let Some(banner) = alchemii_disc::banner::read(&mut disc, None)
            {
                entry.banner = banner;
            }
        }
        Ok(())
    })
}

/// Removes every build of one game (`group_key`).
#[cfg(feature = "gui")]
pub(crate) fn remove_group(root: &Path, group: &str) -> Result<()> {
    edit(root, |entries| {
        entries.retain(|entry| group_key(&entry.identity) != group);
        Ok(())
    })
}

pub(crate) fn read(root: &Path) -> Result<Vec<Entry>> {
    match fs::read(root.join("library.json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

fn edit(root: &Path, update: impl FnOnce(&mut Vec<Entry>) -> Result<()>) -> Result<()> {
    fs::create_dir_all(root)?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".library.lock"))?;
    lock.lock()?;
    let mut entries = read(root)?;
    update(&mut entries)?;
    alchemii_runtime::desktop::write_host_file(
        &root.join("library.json"),
        &serde_json::to_vec_pretty(&entries)?,
    )?;
    Ok(())
}

pub(crate) fn remove(root: &Path, code: &str) -> Result<()> {
    edit(root, |entries| {
        let mut matches = entries.iter().enumerate().filter(|(_, entry)| {
            entry.code.eq_ignore_ascii_case(code)
                || entry.identity.identifier.eq_ignore_ascii_case(code)
                || entry.key().eq_ignore_ascii_case(code)
        });
        let (index, _) = matches
            .next()
            .ok_or_else(|| format!("no build with code {code}"))?;
        if matches.next().is_some() {
            return Err(format!("multiple builds match {code}; specify a listed build key").into());
        }
        entries.remove(index);
        Ok(())
    })
}

pub(crate) fn list(root: &Path) -> Result<()> {
    use std::io::IsTerminal as _;

    let mut entries = read(root)?;
    entries.sort_by(|a, b| a.code.cmp(&b.code).then(a.target.cmp(&b.target)));
    for entry in entries {
        let date = entry.built.duration_since(UNIX_EPOCH)?.as_secs();
        let status = entry.unavailable();
        let gray = status.is_some() && io::stdout().is_terminal();
        let (prefix, suffix) = if gray {
            ("\x1b[90m", "\x1b[0m")
        } else {
            ("", "")
        };
        println!(
            "{prefix}{}  {}  {}  built {date}  {} → {}{}{}{suffix}",
            entry.key(),
            entry.platform.label(),
            entry.name(),
            entry.source.display(),
            entry.executable.display(),
            entry
                .compiled
                .as_ref()
                .map_or_else(String::new, |compiled| format!("  [{compiled}]")),
            status.map_or_else(String::new, |reason| format!("  [{reason}]")),
        );
    }
    Ok(())
}

impl Entry {
    pub fn key(&self) -> String {
        format!(
            "{}:{}:{}@{}{}",
            self.identity.identifier,
            self.identity.disc_number,
            self.identity.revision,
            self.target,
            if self.play_v2 {
                "+play-v2"
            } else if self.fast_float {
                "+fast-float"
            } else {
                ""
            }
        )
    }
}

/// Takes a build out of use, so its game counts as not built until it is built again.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub(crate) fn retire(root: &Path, key: &str) -> Result<()> {
    edit(root, |entries| {
        for entry in entries.iter_mut().filter(|entry| entry.key() == key) {
            entry.superseded = true;
        }
        Ok(())
    })
}

pub(crate) fn mark_played(root: &Path, key: &str) -> Result<()> {
    edit(root, |entries| {
        if let Some(entry) = entries.iter_mut().find(|entry| entry.key() == key) {
            entry.last_played = Some(SystemTime::now());
        }
        Ok(())
    })
}

/// One disc across builds and targets: play time follows the game, not the build.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub(crate) fn identity_key(identity: &Identity) -> String {
    format!(
        "{}:{}:{}",
        identity.identifier, identity.disc_number, identity.revision
    )
}

/// Seconds played per disc (`identity_key`), in `play-time.json` next to the library.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub(crate) fn play_times(root: &Path) -> Result<std::collections::BTreeMap<String, u64>> {
    match fs::read(root.join("play-time.json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Default::default()),
        Err(error) => Err(error.into()),
    }
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub(crate) fn add_play_time(root: &Path, identity: &str, seconds: u64) -> Result<()> {
    fs::create_dir_all(root)?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".library.lock"))?;
    lock.lock()?;
    let mut times = play_times(root)?;
    *times.entry(identity.to_owned()).or_default() += seconds;
    alchemii_runtime::desktop::write_host_file(
        &root.join("play-time.json"),
        &serde_json::to_vec_pretty(&times)?,
    )?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use alchemii_runtime::PLAY_INTERFACE_VERSION;

    /// Installs a made-up channel in the storage area at `root`: one program that does nothing,
    /// and `data`. Returns its record.
    pub(crate) fn install(root: &Path, title: u64, version: u16, data: &[u8]) -> PathBuf {
        use alchemii_disc::installed::{record_name, title_record};
        use sha1::Sha1;
        let mut program = vec![0; 0x120];
        for (at, word) in [
            (0, 0x100u32),
            (0x48, 0x8000_4000),
            (0x90, 0x20),
            (0xe0, 0x8000_4000),
        ] {
            program[at..at + 4].copy_from_slice(&word.to_be_bytes());
        }
        let mut metadata = vec![0; 0x1e4];
        metadata[0x18c..0x194].copy_from_slice(&title.to_be_bytes());
        metadata[0x1dc..0x1de].copy_from_slice(&version.to_be_bytes());
        metadata[0x1de..0x1e0].copy_from_slice(&2u16.to_be_bytes());
        let put = |path: &str, bytes: &[u8]| {
            let mut record = vec![0; 19];
            record[8] = 1;
            record.extend(bytes);
            fs::write(root.join(record_name(path)), record).unwrap();
        };
        let [high, low] = [title >> 32, title & 0xffff_ffff].map(|half| format!("{half:08x}"));
        for (index, bytes) in [(0u16, data), (1, &program[..])] {
            metadata.extend(u32::from(index).to_be_bytes());
            metadata.extend(index.to_be_bytes());
            metadata.extend(1u16.to_be_bytes());
            metadata.extend((bytes.len() as u64).to_be_bytes());
            metadata.extend(Sha1::digest(bytes));
            put(
                &format!("/title/{high}/{low}/content/{index:08x}.app"),
                bytes,
            );
        }
        put(&format!("/title/{high}/{low}/content/title.tmd"), &metadata);
        put(&format!("/ticket/{high}/{low}.tik"), &[0; 0x2a4]);
        title_record(root, title)
    }

    #[test]
    fn a_channel_whose_file_is_gone_plays_its_installed_copy_only_if_it_is_the_same() {
        const TITLE: u64 = 0x0001_0001_5445_5354;
        let root = std::env::temp_dir().join(format!("alchemii-copy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        // It was built from a file that is the same as what is installed.
        let record = install(&root, TITLE, 2, b"data");
        let file = root.join("channel");
        let build = root.join("build");
        fs::write(&file, "").unwrap();
        fs::write(&build, "").unwrap();
        let meta = build.metadata().unwrap();
        let disc = Disc::open(&record).unwrap();
        let entry = |contents: Option<String>| Entry {
            code: "TEST".into(),
            identity: disc.identity.clone(),
            title: Some(TITLE),
            platform: Platform::Channel,
            source: file.clone(),
            executable: build.clone(),
            target: crate::launcher::host().unwrap(),
            built: SystemTime::now(),
            last_played: None,
            window: true,
            fast_float: true,
            play_v2: true,
            banner: Default::default(),
            artifact_modified: meta.modified().ok(),
            artifact_size: meta.len(),
            superseded: false,
            alchemii: VERSION.into(),
            host: None,
            interface: Some(PLAY_INTERFACE_VERSION),
            compiled: None,
            open_settings: true,
            contents,
        };
        let plays = |contents: Option<String>| {
            edit(&root, |entries| {
                *entries = vec![entry(contents)];
                Ok(())
            })
            .unwrap();
            let entry = crate::launcher::resolve(&root, TITLE, true).unwrap();
            entry.map(|entry| entry.source)
        };
        let same = contents(&disc);
        assert!(same.is_some());
        assert_eq!(plays(same.clone()), Some(file.clone()));
        fs::remove_file(&file).unwrap();
        assert_eq!(plays(same.clone()), Some(record.clone()));
        // A build from before this was recorded says nothing about what it was built from.
        assert_eq!(plays(None), None);
        // Another version, other data, a damaged content, and nothing installed.
        install(&root, TITLE, 3, b"data");
        assert_eq!(plays(same.clone()), None);
        install(&root, TITLE, 2, b"Data");
        assert_eq!(plays(same.clone()), None);
        install(&root, TITLE, 2, b"data");
        assert_eq!(plays(same.clone()), Some(record.clone()));
        let content = "/title/00010001/54455354/content/00000000.app";
        let content = root.join(alchemii_disc::installed::record_name(content));
        let mut bytes = fs::read(&content).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&content, bytes).unwrap();
        assert_eq!(plays(same.clone()), None);
        fs::remove_file(&record).unwrap();
        assert_eq!(plays(same), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_library_outlives_app_versions_and_a_standalone_build_does_not() {
        // Any file will do for the source and the build.
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let meta = file.metadata().unwrap();
        let entry = |alchemii: &str, interface: Option<u32>| -> Entry {
            let mut entry = serde_json::json!({
                "code": "PPSP",
                "identity": {"identifier": "PPSP00", "disc_number": 0, "revision": 0, "console": "GameCube"},
                "title": null, "platform": "GameCube", "source": file, "executable": file,
                "target": "here", "built": meta.modified().unwrap(), "last_played": null,
                "window": true, "fast_float": true, "play_v2": true, "banner": alchemii_disc::banner::Banner::default(),
                "artifact_modified": meta.modified().unwrap(), "artifact_size": meta.len(),
                "superseded": false, "alchemii": alchemii,
            });
            if let Some(interface) = interface {
                entry["interface"] = interface.into();
            }
            serde_json::from_value(entry).unwrap()
        };
        assert!(entry(VERSION, None).ready("here"));
        assert!(!entry("0.0.1", None).ready("here"));
        assert!(entry("0.0.1", Some(PLAY_INTERFACE_VERSION)).ready("here"));

        // What compiled it, or no record of that, never makes a library outdated.
        for compiler in ["llvm", "alchemii", "from the future"] {
            let mut entry = entry("0.0.1", Some(PLAY_INTERFACE_VERSION));
            assert!(entry.compiled.is_none());
            entry.compiled = Some(crate::pipeline::Compiled {
                compiler: compiler.into(),
                version: "0.0.1".into(),
                ..Default::default()
            });
            let entry: Entry =
                serde_json::from_str(&serde_json::to_string(&entry).unwrap()).unwrap();
            assert!(entry.ready("here") && entry.refused().is_none());
        }

        let older = entry(VERSION, Some(PLAY_INTERFACE_VERSION - 1));
        assert!(!older.ready("here"));
        assert_eq!(older.refused(), Some(Refused::Older));
        let newer = entry(VERSION, Some(PLAY_INTERFACE_VERSION + 1));
        assert_eq!(newer.refused(), Some(Refused::Newer));

        // One this app could not load counts as not built.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("library-test-{}", std::process::id()));
        let library = entry(VERSION, Some(PLAY_INTERFACE_VERSION));
        let key = library.key();
        edit(&root, |entries| {
            entries.push(library);
            Ok(())
        })
        .unwrap();
        assert!(read(&root).unwrap()[0].ready("here"));
        retire(&root, &key).unwrap();
        assert!(!read(&root).unwrap()[0].ready("here"));
        fs::remove_dir_all(&root).unwrap();

        // A library plays in this app, a standalone build by itself.
        let command =
            |entry: &Entry| crate::launcher::command(entry, Path::new("root"), None, false);
        let library = command(&entry(VERSION, Some(PLAY_INTERFACE_VERSION)));
        assert_eq!(library.get_program(), std::env::current_exe().unwrap());
        assert_eq!(library.get_args().next().unwrap(), "play");
        assert_eq!(
            command(&entry(VERSION, None)).get_program(),
            file.as_os_str()
        );
    }
}
