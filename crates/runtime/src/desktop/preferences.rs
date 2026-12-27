//! Per-user settings shared by display preferences and pointer calibration.

use std::{io::ErrorKind, path::Path};

use alchemii_gui::display::{self, Preferences, Values};
use serde_json::{Value, json};

pub(super) fn read(path: &Path) -> Result<Value, String> {
    match std::fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(json!({})),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

pub(super) fn edit<T>(path: &Path, update: impl FnOnce(&mut Value) -> T) -> Result<T, String> {
    let parent = path.parent().ok_or("settings path has no parent")?;
    let _lock = (|| {
        std::fs::create_dir_all(parent)?;
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(parent.join(".settings.lock"))?;
        lock.lock()?;
        Ok::<_, std::io::Error>(lock)
    })()
    .map_err(|error| format!("{}: {error}", path.display()))?;
    let mut settings = read(path)?;
    if !settings.is_object() {
        return Err("settings.json must hold a JSON object".into());
    }
    let before = settings.clone();
    let result = update(&mut settings);
    if settings != before {
        let bytes = serde_json::to_vec_pretty(&settings).map_err(|error| error.to_string())?;
        super::write_host_file(path, &bytes)
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(result)
}

pub(super) fn load(
    legacy: &Path,
    config: Option<&Path>,
    flags: Values,
    identity: Option<&display::Identity>,
) -> Result<Preferences, String> {
    load_at(&super::paths::settings()?, legacy, config, flags, identity)
}

pub(super) fn load_at(
    path: &Path,
    legacy: &Path,
    config: Option<&Path>,
    flags: Values,
    identity: Option<&display::Identity>,
) -> Result<Preferences, String> {
    let mut settings = read(path)?;
    if settings.get("display_preferences_migrated").is_none() {
        let same_file = config.is_some_and(|path| {
            path == legacy
                || path.canonicalize().ok().is_some_and(|path| {
                    legacy
                        .canonicalize()
                        .is_ok_and(|candidate| candidate == path)
                })
        });
        let legacy = if same_file {
            Value::Null
        } else {
            read(legacy).unwrap_or_default()
        };
        settings = edit(path, |settings| {
            display::migrate(settings, &legacy);
            settings.clone()
        })?;
    }
    let config = config.map(read).transpose()?.unwrap_or_default();
    let mut reported = std::collections::BTreeSet::new();
    Ok(Preferences::read(
        &settings,
        display::select(&config, |_| {}),
        flags,
        identity,
        |key| {
            if reported.insert(key.to_owned()) {
                eprintln!("display: invalid value for {key} in settings.json");
            }
        },
    ))
}

/// A top-level entry of the per-user settings file that the session itself doesn't read (the
/// Rune shell's overlay preferences, say).
/// Reads a JSON settings file such as the home menu's configuration file (an empty object
/// when it doesn't exist).
pub fn read_settings_file(path: &Path) -> Result<Value, String> {
    read(path)
}

/// Edits a JSON settings file under the settings lock, writing it only when it changed.
pub fn edit_settings_file(
    path: &Path,
    update: impl FnOnce(&mut serde_json::Map<String, Value>),
) -> Result<(), String> {
    edit(path, |settings| {
        if let Some(object) = settings.as_object_mut() {
            update(object);
        }
    })
}

pub fn user_setting(key: &str) -> Result<Option<Value>, String> {
    Ok(read(&super::paths::settings()?)?.get(key).cloned())
}

pub fn save_user_setting(key: &str, value: Value) -> Result<(), String> {
    edit(&super::paths::settings()?, |settings| {
        settings[key] = value;
    })
}

pub fn home_display_preferences(
    legacy: &Path,
    config: Option<&Path>,
) -> Result<Preferences, String> {
    load(legacy, config, Values::new(), None)
}

pub fn save_display_preferences(
    identity: Option<&display::Identity>,
    changes: &display::Edits,
) -> Result<(), String> {
    edit(&super::paths::settings()?, |settings| {
        display::update(settings, identity, changes);
    })
}

pub(super) fn identity(disc: &super::Disc) -> Option<display::Identity> {
    let header = &disc.identity;
    let length = if disc.channel.is_some() { 16 } else { 6 };
    (header.identifier.len() == length).then(|| display::Identity {
        disc_id: header.identifier.clone(),
        disc_number: header.disc_number,
        revision: header.revision,
    })
}

/// Translate the resolved display values to the shell's launch and presentation options.
pub(super) fn resolve_args(
    args: &mut super::Arguments,
    values: &display::Resolved,
) -> Result<(), String> {
    use super::Settings;
    let json = Value::Object(
        values
            .iter()
            .map(|(key, row)| ((*key).into(), row.effective.clone()))
            .collect(),
    );
    let settings: Settings = serde_json::from_value(json).map_err(|error| error.to_string())?;
    args.gpu = Some(matches!(settings.renderer, Some(super::Renderer::Gpu)));
    args.scale = settings.scale;
    args.msaa = settings.msaa;
    args.anisotropy = settings.anisotropy;
    args.display_widescreen = settings.display_widescreen;
    args.settings.widescreen_hud = settings.widescreen_hud;
    args.settings.texture_pack = settings.texture_pack;
    args.settings.texture_dump = settings.texture_dump;
    args.filter = alchemii_render::display::Options {
        filter: settings.display_filter,
        sharpness: settings
            .sharpness
            .map_or(alchemii_render::display::DEFAULT_SHARPNESS, |v| v as f32),
        fit: settings.display_fit,
    };
    args.presentation.vsync = settings.vsync;
    args.presentation.pacing = settings.frame_pacing;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alchemii_gui::display::{Capabilities, Gpu, Source, Surface};

    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("alchemii-display-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn write(&self, name: &str, value: &Value) -> std::path::PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn host() -> Capabilities {
        let surface = Surface {
            vsync_on: true,
            vsync_off: true,
        };
        Capabilities {
            upscaler: alchemii_gui::display::Upscaler::Fsr1,
            gpu: Some(Gpu {
                max_texture_size: 8_192,
                samples: vec![1, 4],
                anisotropy: true,
                surface: surface.clone(),
            }),
            software: surface,
        }
    }

    fn disc(id: &str) -> display::Identity {
        display::Identity {
            disc_id: id.into(),
            disc_number: 0,
            revision: 0,
        }
    }

    /// The Wii Menu has no disc: it takes the saved scale as every title does, and its own.
    #[test]
    fn the_wii_menu_runs_at_the_saved_scale() {
        let scratch = Scratch::new("wii-menu");
        let scale = |settings: Value| {
            let path = scratch.write("settings.json", &settings);
            let menu = disc("0000000100000002");
            let legacy = scratch.0.join("config.json");
            let saved = load_at(&path, &legacy, None, Values::new(), Some(&menu)).unwrap();
            let mut args = crate::desktop::Arguments::default();
            resolve_args(&mut args, &saved.resolve(&host())).unwrap();
            args.scale
        };
        assert_eq!(scale(json!({"scale": 3})), Some(3));
        let own = json!([{
            "disc_id": "0000000100000002", "disc_number": 0, "revision": 0,
            "display": {"scale": 2},
        }]);
        let both = json!({"scale": 3, "display_overrides": own});
        assert_eq!(scale(both), Some(2));
    }

    #[test]
    fn migrates_the_default_configuration_once_and_leaves_it_unchanged() {
        let scratch = Scratch::new("migrate");
        let legacy = scratch.write(
            "config.json",
            &json!({"gpu": true, "scale": 3, "msaa": 4, "anisotropy": 5, "language": 1}),
        );
        let before = std::fs::read(&legacy).unwrap();
        let settings = scratch.0.join("settings.json");
        let preferences = load_at(&settings, &legacy, None, Values::new(), None).unwrap();
        let selected = preferences.resolve(&host());
        assert_eq!(selected["renderer"].effective, "gpu");
        assert_eq!(selected["scale"].effective, 3);
        assert_eq!(selected["msaa"].effective, 4);
        // The invalid value is skipped, not clamped.
        assert_eq!(selected["anisotropy"].source, Source::Default);
        let saved = read(&settings).unwrap();
        assert_eq!(saved["display_preferences_migrated"], true);
        assert!(saved.get("anisotropy").is_none() && saved.get("language").is_none());
        assert_eq!(std::fs::read(&legacy).unwrap(), before);

        // Later changes to the configuration file are not migrated again.
        scratch.write("config.json", &json!({"scale": 1, "renderer": "software"}));
        let selected = load_at(&settings, &legacy, None, Values::new(), None)
            .unwrap()
            .resolve(&host());
        assert_eq!(selected["scale"].effective, 3);
        assert_eq!(selected["renderer"].effective, "gpu");
    }

    #[test]
    fn an_explicit_configuration_file_is_never_a_migration_source() {
        let scratch = Scratch::new("explicit");
        let config = scratch.write("explicit.json", &json!({"scale": 2, "msaa": 4}));
        let settings = scratch.0.join("settings.json");
        let preferences = load_at(&settings, &config, Some(&config), Values::new(), None).unwrap();
        let saved = read(&settings).unwrap();
        assert_eq!(saved["display_preferences_migrated"], true);
        assert!(saved.get("scale").is_none() && saved.get("msaa").is_none());
        let selected = preferences.resolve(&host());
        assert_eq!(selected["scale"].source, Source::Config);
        assert_eq!(selected["scale"].effective, 2);
        assert_eq!(selected["msaa"].effective, 4);
    }

    #[test]
    fn edits_reach_only_the_per_user_file_and_precedence_survives_a_reopen() {
        let scratch = Scratch::new("precedence");
        let config = scratch.write("explicit.json", &json!({"scale": 2, "vsync": "on"}));
        let config_bytes = std::fs::read(&config).unwrap();
        let none = scratch.write("legacy.json", &json!({}));
        let settings = scratch.0.join("settings.json");
        let (first, second) = (disc("DISCA1"), disc("DISCB1"));
        let global = display::Edits::from([("msaa".into(), Some(json!(4)))]);
        edit(&settings, |value| display::update(value, None, &global)).unwrap();
        let first_override = display::Edits::from([("scale".into(), Some(json!(3)))]);
        let second_override = display::Edits::from([("scale".into(), Some(json!(4)))]);
        edit(&settings, |value| {
            display::update(value, Some(&first), &first_override);
            display::update(value, Some(&second), &second_override);
        })
        .unwrap();
        let flag = display::select(&json!({"scale": 1}), |_| {});
        let load = |identity, flags: Values| {
            load_at(&settings, &none, Some(&config), flags, identity)
                .unwrap()
                .resolve(&host())
        };
        // Discs keep separate overrides over one global value; flags win, including scale 1.
        assert_eq!(load(Some(&first), Values::new())["scale"].effective, 3);
        assert_eq!(load(Some(&second), Values::new())["scale"].effective, 4);
        let flagged = load(Some(&first), flag.clone());
        assert_eq!(flagged["scale"].effective, 1);
        assert_eq!(flagged["scale"].source, Source::Flag);
        assert_eq!(load(Some(&first), Values::new())["msaa"].effective, 4);
        // An unrelated edit under flags leaves the saved choices intact.
        let unrelated = display::Edits::from([("anisotropy".into(), Some(json!(4)))]);
        edit(&settings, |value| {
            display::update(value, Some(&first), &unrelated)
        })
        .unwrap();
        let reopened = load(Some(&first), Values::new());
        assert_eq!(reopened["scale"].effective, 3);
        assert_eq!(reopened["anisotropy"].effective, 4);
        // Clearing the override inherits the configured value again.
        let clear = display::Edits::from([("scale".into(), None)]);
        edit(&settings, |value| {
            display::update(value, Some(&first), &clear)
        })
        .unwrap();
        assert_eq!(load(Some(&first), Values::new())["scale"].effective, 2);
        assert_eq!(load(Some(&second), Values::new())["scale"].effective, 4);
        assert_eq!(std::fs::read(&config).unwrap(), config_bytes);
    }
}
