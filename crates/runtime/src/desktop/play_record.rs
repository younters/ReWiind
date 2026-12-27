//! Recordings of play for benchmarks (spec 06e section 9): a folder with the input as the
//! game was given it, the saves as they were at the start, and what else shapes the run, so
//! that `scripts/replay_recording.py` plays the same on any build. The menu asks for one
//! with [`RECORD_ENV`]; builds without the `dev-record` feature do not look.

use super::{Arguments, input_record::InputRecorder, storage, write_host_file};
use crate::{Config, HardwareConfig, Profile};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

/// The folder to record into. An environment variable for the same reason as
/// [`super::RESUME_ENV`].
pub const RECORD_ENV: &str = "ALCHEMII_RECORD";

const ABOUT: &str = "recording.json";
const INPUT: &str = "input.txt";
const SETTINGS: &str = "settings.json";
const STORAGE: &str = "storage";
const CARD: &str = "card-a.raw";

/// What the menu asked for.
pub(super) struct Request {
    pub folder: PathBuf,
    pub disc: PathBuf,
}

impl Request {
    pub fn from_environment(disc: &Path) -> Option<Self> {
        let folder = cfg!(feature = "dev-record")
            .then(|| std::env::var_os(RECORD_ENV))
            .flatten()?;
        Some(Self {
            folder: folder.into(),
            disc: std::path::absolute(disc).unwrap_or_else(|_| disc.to_owned()),
        })
    }
}

/// How the session runs, as far as [`Arguments`] does not say.
pub(super) struct Run<'a> {
    pub config: &'a Config,
    pub hardware: &'a HardwareConfig,
    /// The storage area, whose lock the session holds.
    pub storage: Option<&'a Path>,
    /// Slot A's card file when no option names one.
    pub default_card: Option<&'a Path>,
    pub gpu: bool,
}

pub(super) struct PlayRecord {
    folder: PathBuf,
    about: Value,
    core_hz: u32,
}

impl PlayRecord {
    /// Copies what the run starts from. Call before the storage and cards are read.
    pub fn start(
        request: &Request,
        args: &Arguments,
        run: &Run<'_>,
    ) -> Result<(Self, InputRecorder), String> {
        let folder = &request.folder;
        let context =
            |error: io::Error| format!("couldn't record to {}: {error}", folder.display());
        let saves = folder.join(STORAGE);
        fs::create_dir_all(&saves).map_err(context)?;
        let wii = run.config.profile == Profile::Wii;
        if wii && let Some(storage) = run.storage {
            storage::copy_records(storage, &saves).map_err(context)?;
        }

        let mut options = options(args, run.gpu);
        for (index, slot) in ["a", "b"].into_iter().enumerate() {
            let given = args.card_paths[index].as_deref();
            let Some(card) = given.or(run.default_card.filter(|_| index == 0)) else {
                continue;
            };
            options.push(format!("--card-{slot}"));
            if ["none", "memory"]
                .map(OsStr::new)
                .contains(&card.as_os_str())
            {
                options.push(card.display().to_string());
            } else {
                let name = CARD.replace("-a", &format!("-{slot}"));
                copy_if_there(card, &saves.join(&name)).map_err(context)?;
                options.push(format!("{{storage}}/{name}"));
            }
            if let Some(blocks) = args.card_blocks[index] {
                options.push(format!("--card-{slot}-blocks"));
                options.push(blocks.to_string());
            }
        }

        let mut settings = settings(args, run.hardware);
        for (key, path) in [
            ("boot_rom", &args.settings.boot_rom),
            ("dsp_irom", &args.settings.dsp_irom),
            ("dsp_coefficients", &args.settings.dsp_coefficients),
        ] {
            if let Some(path) = path {
                fs::copy(path, folder.join(key)).map_err(context)?;
                settings[key] = json!(key);
            }
        }
        write_json(&folder.join(SETTINGS), &settings).map_err(context)?;

        let game = args.game.as_ref();
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let record = Self {
            about: json!({
                "format": 1,
                "state": "recording",
                "game": game,
                "name": std::env::var(super::NAME_ENV).ok(),
                "console": if wii { "wii" } else { "gc" },
                "core_hz": run.config.core_hz,
                "pal": run.config.pal,
                "clock_start": run.hardware.clock_start,
                "clock_bias": run.hardware.clock_bias,
                "started": started,
                "revision": option_env!("ALCHEMII_REVISION"),
                "app": std::env::current_exe().ok(),
                "library": super::artifact().ok(),
                "disc": request.disc,
                "input": INPUT,
                "settings": SETTINGS,
                "storage": STORAGE,
                "args": options,
            }),
            folder: folder.clone(),
            core_hz: run.config.core_hz,
        };
        write_json(&folder.join(ABOUT), &record.about).map_err(context)?;
        eprintln!("recording play to {}", folder.display());
        Ok((record, InputRecorder::new(folder.join(INPUT))))
    }

    /// Whole seconds played at guest time `time`.
    #[cfg_attr(not(feature = "window-shell"), allow(dead_code))]
    pub fn seconds(&self, time: u64) -> u64 {
        time / u64::from(self.core_hz)
    }

    /// Ends the recording; `input` goes on in memory.
    pub fn end(mut self, input: &Rc<RefCell<InputRecorder>>, reason: &str) -> Result<(), String> {
        let mut input = input.borrow_mut();
        input.end()?;
        self.about["state"] = json!("ended");
        self.about["ended"] = json!(reason);
        if let Some((fields, cycles)) = input.checked() {
            self.about["fields"] = json!(fields);
            self.about["cycles"] = json!(cycles);
        }
        eprintln!("recording ended: {reason}");
        write_json(&self.folder.join(ABOUT), &self.about)
            .map_err(|error| format!("{}: {error}", self.folder.display()))
    }
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    write_host_file(path, &serde_json::to_vec_pretty(value)?)
}

fn copy_if_there(from: &Path, to: &Path) -> io::Result<()> {
    match fs::copy(from, to) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result.map(|_| ()),
    }
}

/// The options that make a headless run play as this one, without the paths.
fn options(args: &Arguments, gpu: bool) -> Vec<String> {
    let mut options = Vec::new();
    if args.fast.play {
        options.push("--play".into());
    } else if !args.fast.is_off() {
        options.push(format!("--fast={}", args.fast.resolved_names().join(",")));
    }
    if args.fast.dsp {
        options.push("--fast-dsp-quantum".into());
        options.push(args.fast.dsp_quantum_ms.to_string());
    }
    options.push("--renderer".into());
    options.push(if gpu { "gpu" } else { "software" }.into());
    if gpu && let Some(scale) = args.scale {
        options.push("--scale".into());
        options.push(scale.to_string());
    }
    for (option, given) in [
        ("--exact-copies", args.exact_copies),
        ("--fallback", args.fallback),
        ("--launched", args.launched),
    ] {
        if given {
            options.push(option.into());
        }
    }
    // The script carries the extensions.
    for (number, remote) in (1..).zip(&args.remote_extensions) {
        if remote.motion_plus {
            options.push(format!("--remote-{number}-motion-plus"));
        }
    }
    options
}

/// The settings a game can notice, for `--config`.
fn settings(args: &Arguments, hardware: &HardwareConfig) -> Value {
    let given = &args.settings;
    let mut hardware = json!(hardware);
    if let Some(fields) = hardware.as_object_mut() {
        // Their absence means "as the play mode likes" (`Settings::resolved_hardware`).
        let explicit = given.hardware.as_ref();
        if !explicit.is_some_and(|given| given.cable_explicit) {
            fields.remove("cable_type");
        }
        if !explicit.is_some_and(|given| given.progressive_explicit) {
            fields.remove("progressive");
        }
    }
    let mut settings = json!({"hardware": hardware, "dsp_silent": given.dsp_silent});
    for (key, value) in [
        ("region", json!(given.region)),
        ("language", json!(given.language)),
        ("widescreen", json!(given.widescreen)),
    ] {
        if !value.is_null() {
            settings[key] = value;
        }
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_holds_the_saves_and_settings_of_its_start() {
        let root = std::env::temp_dir().join(format!("alchemii-record-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let area = root.join("area");
        fs::create_dir_all(&area).unwrap();
        fs::write(area.join(storage::encode("/shared2")), "before").unwrap();
        fs::write(area.join("library.json"), "[]").unwrap();
        fs::write(root.join("card-a.raw"), "card").unwrap();
        let mut args = Arguments {
            launched: true,
            scale: Some(2),
            ..Arguments::default()
        };
        args.settings.region = Some(alchemii_wii::Region::Jpn);
        args.remote_extensions[1].motion_plus = true;
        let config = Config::new(Profile::Wii);
        let hardware = HardwareConfig {
            clock_start: 77,
            ..HardwareConfig::default()
        };
        let request = Request {
            folder: root.join("recordings/ABCD01/now"),
            disc: "/games/a.wad".into(),
        };
        let run = Run {
            config: &config,
            hardware: &hardware,
            storage: Some(&area),
            default_card: Some(&root.join("card-a.raw")),
            gpu: true,
        };
        let (record, input) = PlayRecord::start(&request, &args, &run).unwrap();
        // The game saves while it is recorded.
        fs::write(area.join(storage::encode("/shared2")), "after").unwrap();

        let folder = &request.folder;
        let saves = folder.join(STORAGE);
        let mut names: Vec<_> = fs::read_dir(&saves)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["card-a.raw".to_owned(), storage::encode("/shared2")]
        );
        assert_eq!(fs::read(saves.join(&names[1])).unwrap(), b"before");

        let about =
            || -> Value { serde_json::from_slice(&fs::read(folder.join(ABOUT)).unwrap()).unwrap() };
        assert_eq!(about()["state"], "recording");
        assert_eq!(about()["disc"], "/games/a.wad");
        let options: Vec<String> = serde_json::from_value(about()["args"].clone()).unwrap();
        assert_eq!(
            options.join(" "),
            "--renderer gpu --scale 2 --launched --remote-2-motion-plus \
             --card-a {storage}/card-a.raw"
        );
        let settings = super::super::Settings::load(&folder.join(SETTINGS)).unwrap();
        assert_eq!(settings.region, Some(alchemii_wii::Region::Jpn));
        let resolved = settings.resolved_hardware(false);
        assert_eq!(json!(resolved), json!(hardware));

        let input = Rc::new(RefCell::new(input));
        input.borrow_mut().field(60, 1000);
        record.end(&input, "The game was closed").unwrap();
        assert_eq!(about()["state"], "ended");
        assert_eq!(about()["cycles"], 1000);
        assert!(folder.join(INPUT).exists());
        fs::remove_dir_all(root).unwrap();
    }
}
