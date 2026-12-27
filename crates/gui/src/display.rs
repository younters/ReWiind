//! Display preference resolution, and the rows the settings menus show.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub type Values = Map<String, Value>;

#[derive(Clone, Copy)]
struct Control {
    key: &'static str,
    label: &'static str,
    choices: &'static [(&'static str, &'static str)],
    restart: &'static str,
}

/// What the Spatial filter runs on the back end that draws the pictures (spec 04c section 5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Upscaler {
    /// Metal: Apple's MetalFX. Not `available` before macOS 13 or on a GPU it doesn't support.
    MetalFx { available: bool },
    /// Vulkan: AMD FSR 1.0.
    Fsr1,
    /// The browser, with WebGPU or without: this project's own shader.
    #[default]
    Own,
}

impl Upscaler {
    /// Whether it has a sharpness to set.
    pub fn sharpens(self) -> bool {
        !matches!(self, Upscaler::MetalFx { .. })
    }
}

/// The size of the last picture shown and of its place in the window, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    pub picture: [u32; 2],
    pub output: [u32; 2],
}

/// The Spatial filter's name, and what is drawn instead when it can't run. The one place that
/// says either; `shown` is known only while a game runs.
pub fn spatial(upscaler: Upscaler, shown: Option<Shown>) -> (&'static str, Option<&'static str>) {
    let equal = shown.is_some_and(|shown| shown.picture == shown.output);
    let larger = shown
        .is_some_and(|Shown { picture, output }| picture[0] > output[0] || picture[1] > output[1]);
    match upscaler {
        Upscaler::MetalFx { available } => (
            "MetalFX Spatial",
            if !available {
                Some(
                    "Sharp smooth is used instead: MetalFX needs macOS 13 or later and a \
                     supported GPU.",
                )
            } else if larger || equal {
                Some(
                    "Sharp smooth is used instead: the picture is already as large as its place \
                     in the window.",
                )
            } else {
                None
            },
        ),
        Upscaler::Fsr1 | Upscaler::Own => (
            if upscaler == Upscaler::Fsr1 {
                "FSR 1.0 upscaling"
            } else {
                "Spatial upscaling"
            },
            if larger {
                Some("Smooth is used instead: the picture is larger than its place in the window.")
            } else if equal {
                Some("Not needed now: the picture already fits its place in the window exactly.")
            } else {
                None
            },
        ),
    }
}

const CONTROLS: &[Control] = &[
    Control {
        key: "renderer",
        label: "Renderer",
        choices: &[
            ("null", "Automatic"),
            ("\"gpu\"", "GPU"),
            ("\"software\"", "Software"),
        ],
        restart: "The renderer is selected at boot.",
    },
    Control {
        key: "scale",
        label: "Internal resolution",
        // The usual picture; a game's own may be a little smaller.
        choices: &[
            ("1", "Original (640×480)"),
            ("2", "2× (1280×960)"),
            ("3", "3× (1920×1440)"),
            ("4", "4× (2560×1920)"),
        ],
        restart: "",
    },
    Control {
        key: "display_fit",
        label: "Picture size",
        choices: &[
            ("\"fill\"", "Fill the window"),
            ("\"whole\"", "Nearest whole size"),
        ],
        restart: "",
    },
    Control {
        key: "display_filter",
        label: "Picture smoothing",
        choices: &[
            ("\"sharp-bilinear\"", "Sharp smooth"),
            ("\"nearest\"", "Sharp pixels"),
            ("\"bilinear\"", "Smooth"),
            // Shown under the name `spatial` gives.
            ("\"spatial\"", ""),
        ],
        restart: "",
    },
    Control {
        key: "sharpness",
        label: "Sharpness",
        choices: &[("0.5", "0.5")],
        restart: "",
    },
    Control {
        key: "display_widescreen",
        label: "Widescreen",
        choices: &[
            ("\"off\"", "Off"),
            ("\"aspect\"", "Aspect only"),
            ("\"auto\"", "Full"),
        ],
        restart: "",
    },
    Control {
        key: "widescreen_hud",
        label: "Widescreen HUD",
        choices: &[("\"center\"", "Centre"), ("\"stretch\"", "Stretch")],
        restart: "",
    },
    Control {
        key: "msaa",
        label: "Anti-aliasing (MSAA)",
        choices: &[("1", "Off"), ("2", "2×"), ("4", "4×"), ("8", "8×")],
        restart: "",
    },
    Control {
        key: "anisotropy",
        label: "Anisotropic filtering",
        choices: &[
            ("1", "Off"),
            ("2", "2×"),
            ("4", "4×"),
            ("8", "8×"),
            ("16", "16×"),
        ],
        restart: "",
    },
    Control {
        key: "vsync",
        label: "VSync",
        choices: &[
            ("\"default\"", "Default"),
            ("\"on\"", "On"),
            ("\"off\"", "Off"),
        ],
        restart: "",
    },
    Control {
        key: "frame_pacing",
        label: "Frame pacing",
        choices: &[
            ("\"default\"", "Default"),
            ("\"guest\"", "Guest"),
            ("\"immediate\"", "Immediate"),
        ],
        restart: "",
    },
    Control {
        key: "texture_pack",
        label: "Texture pack",
        choices: &[("\"off\"", "Off"), ("\"Pack\"", "On")],
        restart: "The texture pack is opened at boot.",
    },
    Control {
        key: "texture_dump",
        label: "Texture dumping",
        choices: &[("false", "Off"), ("true", "On")],
        restart: "Dumping starts with the first eligible draw.",
    },
];

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Identity {
    pub disc_id: String,
    pub disc_number: u8,
    pub revision: u8,
}

impl Identity {
    fn matches(&self, entry: &Value) -> bool {
        entry["disc_id"].as_str() == Some(&self.disc_id)
            && entry["disc_number"].as_u64() == Some(self.disc_number.into())
            && entry["revision"].as_u64() == Some(self.revision.into())
    }

    fn last<'a>(&self, settings: &'a Value) -> Option<&'a Value> {
        settings["display_overrides"]
            .as_array()?
            .iter()
            .rfind(|entry| self.matches(entry))
    }
}

pub fn valid_pack(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn value(raw: &str) -> Value {
    serde_json::from_str(raw).expect("display choice is JSON")
}

pub fn select(settings: &Value, mut invalid: impl FnMut(&str)) -> Values {
    CONTROLS
        .iter()
        .filter_map(|control| {
            let candidate = settings.get(control.key)?;
            let valid = if control.key == "texture_pack" {
                candidate.as_str().is_some_and(valid_pack)
            } else if control.key == "sharpness" {
                candidate.as_f64().is_some_and(|v| (0.0..=1.0).contains(&v))
            } else {
                control
                    .choices
                    .iter()
                    .any(|(raw, _)| *candidate == value(raw))
            };
            if !valid {
                invalid(control.key);
            }
            valid.then(|| (control.key.into(), candidate.clone()))
        })
        .collect()
}

pub fn remove_keys(settings: &mut Value) {
    if let Some(object) = settings.as_object_mut() {
        for control in CONTROLS {
            object.remove(control.key);
        }
        object.remove("gpu");
    }
}

pub fn migrate(settings: &mut Value, legacy: &Value) {
    let Some(settings) = settings.as_object_mut() else {
        return;
    };
    if settings.contains_key("display_preferences_migrated") {
        return;
    }
    let mut entries = select(legacy, |_| {});
    if legacy.get("renderer").is_none() && legacy["gpu"] == true {
        entries.insert("renderer".into(), json!("gpu"));
    }
    for (key, value) in entries {
        settings.entry(key).or_insert(value);
    }
    settings.insert("display_preferences_migrated".into(), json!(true));
}

/// An absent edit leaves a key intact. A null edit (represented by None) removes it.
pub type Edits = std::collections::BTreeMap<String, Option<Value>>;

pub fn update(settings: &mut Value, identity: Option<&Identity>, edits: &Edits) {
    let apply = |target: &mut Values| {
        for (key, entry) in edits {
            if let Some(entry) = entry {
                target.insert(key.clone(), entry.clone());
            } else {
                target.remove(key);
            }
        }
    };
    if edits.is_empty() {
        return;
    }
    if let Some(identity) = identity {
        let mut row = identity
            .last(settings)
            .filter(|row| row.is_object())
            .cloned()
            .unwrap_or_else(|| json!(identity));
        let mut display = row["display"].as_object().cloned().unwrap_or_default();
        apply(&mut display);
        let rows = &mut settings["display_overrides"];
        if !rows.is_array() {
            *rows = json!([]);
        }
        let rows = rows.as_array_mut().expect("initialized override rows");
        rows.retain(|row| !identity.matches(row));
        if !display.is_empty()
            || row
                .as_object()
                .expect("override row is an object")
                .keys()
                .any(|key| {
                    !matches!(
                        key.as_str(),
                        "disc_id" | "disc_number" | "revision" | "display"
                    )
                })
        {
            row["display"] = json!(display);
            rows.push(row);
        }
    } else if let Some(settings) = settings.as_object_mut() {
        apply(settings);
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Surface {
    pub vsync_on: bool,
    pub vsync_off: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Gpu {
    pub max_texture_size: u32,
    pub samples: Vec<u32>,
    pub anisotropy: bool,
    pub surface: Surface,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Capabilities {
    pub gpu: Option<Gpu>,
    pub software: Surface,
    /// Of the back end that shows the pictures, whichever renderer draws them.
    pub upscaler: Upscaler,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    Default,
    Global,
    Config,
    Disc,
    Flag,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Selection {
    pub source: Source,
    pub requested: Value,
    pub effective: Value,
    pub reason: Option<&'static str>,
}

pub type Resolved = std::collections::BTreeMap<&'static str, Selection>;

#[derive(Clone, Debug, PartialEq)]
pub struct Preferences {
    pub global: Values,
    pub config: Values,
    pub disc: Values,
    pub flags: Values,
    pub per_disc: bool,
}

impl Preferences {
    pub fn read(
        settings: &Value,
        config: Values,
        flags: Values,
        disc: Option<&Identity>,
        mut invalid: impl FnMut(&str),
    ) -> Self {
        Self {
            global: select(settings, &mut invalid),
            config,
            disc: disc
                .and_then(|identity| identity.last(settings))
                .map_or_else(Values::new, |row| select(&row["display"], &mut invalid)),
            flags,
            per_disc: disc.is_some(),
        }
    }

    pub fn edited(&self, edits: &Edits) -> Self {
        let mut next = self.clone();
        let target = if self.per_disc {
            &mut next.disc
        } else {
            &mut next.global
        };
        for (key, entry) in edits {
            if let Some(entry) = entry {
                target.insert(key.clone(), entry.clone());
            } else {
                target.remove(key);
            }
        }
        next
    }

    pub fn resolve(&self, capabilities: &Capabilities) -> Resolved {
        let mut result: Resolved = CONTROLS
            .iter()
            .map(|control| {
                let (source, requested) = [
                    (Source::Flag, &self.flags),
                    (Source::Disc, &self.disc),
                    (Source::Config, &self.config),
                    (Source::Global, &self.global),
                ]
                .into_iter()
                .find_map(|(source, values)| values.get(control.key).map(|v| (source, v.clone())))
                .unwrap_or_else(|| (Source::Default, value(control.choices[0].0)));
                (
                    control.key,
                    Selection {
                        source,
                        effective: requested.clone(),
                        requested,
                        reason: None,
                    },
                )
            })
            .collect();
        let set = |result: &mut Resolved, key, effective, reason| {
            let row = result.get_mut(key).expect("display control has a default");
            row.effective = effective;
            row.reason = reason;
        };
        if result["vsync"].requested == "on" && result["frame_pacing"].requested == "immediate" {
            let key = if result["vsync"].source < result["frame_pacing"].source {
                "vsync"
            } else {
                "frame_pacing"
            };
            set(
                &mut result,
                key,
                json!("default"),
                Some("VSync On and Immediate cannot be used together."),
            );
        }
        let software = result["renderer"].requested == "software";
        let gpu = capabilities.gpu.as_ref().filter(|_| !software);
        let reason =
            (!software && gpu.is_none()).then_some("A compatible GPU renderer is unavailable.");
        set(
            &mut result,
            "renderer",
            json!(if gpu.is_some() { "gpu" } else { "software" }),
            reason,
        );
        if result["display_widescreen"].requested == "auto"
            && let Some(reason) = unavailable(
                "display_widescreen",
                &json!("auto"),
                gpu,
                &capabilities.software,
                1,
                false,
            )
        {
            set(
                &mut result,
                "display_widescreen",
                json!("aspect"),
                Some(reason),
            );
        }
        let wide = result["display_widescreen"].effective == "auto";
        let surface = gpu.map_or(&capabilities.software, |gpu| &gpu.surface);
        for key in [
            "scale",
            "msaa",
            "anisotropy",
            "vsync",
            "texture_pack",
            "texture_dump",
        ] {
            let request = &result[key].effective;
            if let Some(reason) = unavailable(key, request, gpu, surface, 1, wide) {
                let fallback = match key {
                    "scale" | "msaa" => {
                        let level = request.as_u64().expect("numeric display control");
                        let control = CONTROLS
                            .iter()
                            .find(|control| control.key == key)
                            .expect("registered display control");
                        control
                            .choices
                            .iter()
                            .rev()
                            .map(|(raw, _)| value(raw))
                            .find(|candidate| {
                                candidate.as_u64().expect("numeric display choice") <= level
                                    && unavailable(key, candidate, gpu, surface, 1, wide).is_none()
                            })
                            .unwrap_or_else(|| json!(1))
                    }
                    "anisotropy" => json!(1),
                    "vsync" => json!("default"),
                    "texture_pack" => json!("off"),
                    _ => json!(false),
                };
                set(&mut result, key, fallback, Some(reason));
            }
        }
        result
    }
}

fn unavailable(
    key: &str,
    request: &Value,
    gpu: Option<&Gpu>,
    surface: &Surface,
    scale: u32,
    wide: bool,
) -> Option<&'static str> {
    if key == "vsync" {
        return ((request == "on" && !surface.vsync_on)
            || (request == "off" && !surface.vsync_off))
            .then_some("The surface cannot honor this synchronization policy.");
    }
    let full = key == "display_widescreen" && request == "auto";
    let scale_request = if key == "scale" {
        request.as_u64().unwrap_or(1) as u32
    } else {
        scale
    };
    let needs_gpu = full
        || (key == "scale" && scale_request > 1)
        || (matches!(key, "msaa" | "anisotropy") && request.as_u64().unwrap_or(1) > 1)
        || (key == "texture_pack" && request != "off")
        || (key == "texture_dump" && request == true);
    let Some(gpu) = gpu else {
        return needs_gpu.then_some("Requires the GPU renderer.");
    };
    if (full || (key == "scale" && scale_request > 1))
        && (640 * scale_request * if full || wide { 4 } else { 3 }).div_ceil(3)
            > gpu.max_texture_size
    {
        return Some("The render area exceeds the GPU texture size limit.");
    }
    if key == "msaa"
        && !gpu
            .samples
            .contains(&(request.as_u64().unwrap_or(1) as u32))
    {
        return Some("The GPU color and depth formats do not support this sample count.");
    }
    if key == "anisotropy" && request != 1 && !gpu.anisotropy {
        return Some("The GPU does not support anisotropic filtering.");
    }
    None
}

fn label(control: &Control, selected: &Value) -> &'static str {
    if control.key == "texture_pack" && selected != "off" {
        return "On";
    }
    control
        .choices
        .iter()
        .find_map(|(raw, label)| (value(raw) == *selected).then_some(*label))
        .unwrap_or("")
}

/// One display setting as a settings menu shows it (docs/rune-gui-rust.md, slice 5): only the
/// choices the current platform and back end offer.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub key: &'static str,
    pub label: &'static str,
    /// The requested value, pending edits included.
    pub selected: Value,
    pub selected_label: String,
    /// The choices on offer, in order; for `sharpness` it is empty (a 0–1 slider).
    pub choices: Vec<(Value, String)>,
    /// What runs instead of the request, and why, when they differ.
    pub note: Option<String>,
    /// Set on the command line, so not editable here.
    pub locked: bool,
    pub pending: bool,
    /// Why a change only applies after a restart of a running game, if it does.
    pub restart: &'static str,
}

/// The rows a settings menu shows for `preferences` with `edits` applied. A setting the
/// platform offers no choice for is left out, and so are settings that do nothing with the
/// current selection (the widescreen HUD without full widescreen, sharpness without Spatial).
/// `packs` are the texture pack folders found.
pub fn rows(
    preferences: &Preferences,
    edits: &Edits,
    capabilities: &Capabilities,
    packs: &[String],
) -> Vec<Row> {
    let pending = preferences.edited(edits).resolve(capabilities);
    let gpu = capabilities
        .gpu
        .as_ref()
        .filter(|_| pending["renderer"].effective == "gpu");
    let surface = gpu.map_or(&capabilities.software, |gpu| &gpu.surface);
    let scale = pending["scale"].effective.as_u64().unwrap_or(1) as u32;
    let wide = pending["display_widescreen"].effective == "auto";
    CONTROLS
        .iter()
        .filter_map(|control| {
            let key = control.key;
            if key == "widescreen_hud" && !wide {
                return None;
            }
            if key == "sharpness"
                && (!capabilities.upscaler.sharpens()
                    || pending["display_filter"].effective != "spatial")
            {
                return None;
            }
            let row = &pending[key];
            let mut choices: Vec<(Value, String)> = if key == "sharpness" {
                Vec::new()
            } else if key == "texture_pack" {
                std::iter::once((json!("off"), "Off".to_owned()))
                    .chain(
                        packs
                            .iter()
                            .filter(|name| valid_pack(name))
                            .map(|name| (json!(name), name.clone())),
                    )
                    .collect()
            } else {
                control
                    .choices
                    .iter()
                    .map(|(raw, name)| (value(raw), (*name).to_owned()))
                    .collect()
            };
            let (spatial_name, spatial_note) = spatial(capabilities.upscaler, None);
            let is_spatial = |value: &Value| key == "display_filter" && value == "spatial";
            for (value, name) in &mut choices {
                if is_spatial(value) {
                    spatial_name.clone_into(name);
                }
            }
            choices.retain(|(candidate, _)| {
                if key == "renderer" && candidate == "gpu" {
                    return capabilities.gpu.is_some();
                }
                if key == "texture_pack" && candidate != "off" {
                    return gpu.is_some();
                }
                unavailable(key, candidate, gpu, surface, scale, wide).is_none()
            });
            if key != "sharpness" && choices.len() < 2 {
                return None;
            }
            let selected_label = if key == "sharpness" {
                format!("{:.2}", row.requested.as_f64().unwrap_or(0.5))
            } else if key == "texture_pack" {
                match row.requested.as_str() {
                    Some("off") | None => "Off".to_owned(),
                    Some(name) => name.to_owned(),
                }
            } else if is_spatial(&row.requested) {
                spatial_name.to_owned()
            } else {
                label(control, &row.requested).to_owned()
            };
            let note = (row.requested != row.effective || row.reason.is_some()).then(|| {
                let reason = row.reason.unwrap_or("");
                if row.requested == row.effective {
                    reason.to_owned()
                } else {
                    format!("Runs as {}. {reason}", label(control, &row.effective))
                        .trim_end()
                        .to_owned()
                }
            });
            let note = note.or_else(|| {
                spatial_note
                    .filter(|_| is_spatial(&row.requested))
                    .map(str::to_owned)
            });
            Some(Row {
                key,
                label: control.label,
                selected: row.requested.clone(),
                selected_label,
                choices,
                note,
                locked: row.source == Source::Flag,
                pending: edits.contains_key(key),
                restart: control.restart,
            })
        })
        .collect()
}

/// Why `edits` can't be saved as they stand, if they can't.
pub fn edit_error(
    preferences: &Preferences,
    edits: &Edits,
    capabilities: &Capabilities,
) -> Option<String> {
    let pending = preferences.edited(edits).resolve(capabilities);
    let editing_timing = edits.contains_key("vsync") || edits.contains_key("frame_pacing");
    if editing_timing
        && pending["vsync"].requested == "on"
        && pending["frame_pacing"].requested == "immediate"
    {
        Some(
            "Change VSync from On or choose a frame pacing policy other than Immediate.".to_owned(),
        )
    } else if let Some((key, _)) = pending.iter().find(|(key, row)| {
        row.source == Source::Flag
            && row.reason.is_some()
            && row.effective != preferences.resolve(capabilities)[**key].effective
    }) {
        Some(format!(
            "The command-line option --{} prevents this edit.",
            key.replace('_', "-")
        ))
    } else if !valid_pack(
        pending["texture_pack"]
            .requested
            .as_str()
            .unwrap_or_default(),
    ) {
        Some("Enter a pack name using 1–64 ASCII letters, digits, hyphens or underscores.".into())
    } else {
        None
    }
}

pub fn requires_restart(edits: &Edits) -> bool {
    CONTROLS
        .iter()
        .any(|control| !control.restart.is_empty() && edits.contains_key(control.key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> Capabilities {
        let surface = Surface {
            vsync_on: true,
            vsync_off: true,
        };
        Capabilities {
            upscaler: Upscaler::Fsr1,
            gpu: Some(Gpu {
                max_texture_size: 2_560,
                samples: vec![1, 4],
                anisotropy: true,
                surface: surface.clone(),
            }),
            software: surface,
        }
    }

    fn global(settings: Value) -> Preferences {
        Preferences::read(&settings, Values::new(), Values::new(), None, |_| {})
    }

    fn keys(rows: &[Row]) -> Vec<&'static str> {
        rows.iter().map(|row| row.key).collect()
    }

    #[test]
    fn rows_offer_only_what_the_back_end_supports() {
        let rows = rows(&global(json!({})), &Edits::new(), &host(), &[]);
        // No texture packs found and nothing that depends on full widescreen or Spatial.
        assert_eq!(
            keys(&rows),
            [
                "renderer",
                "scale",
                "display_fit",
                "display_filter",
                "display_widescreen",
                "msaa",
                "anisotropy",
                "vsync",
                "frame_pacing",
                "texture_dump",
            ]
        );
        let msaa = rows.iter().find(|row| row.key == "msaa").unwrap();
        assert_eq!(
            msaa.choices
                .iter()
                .map(|(_, name)| name.as_str())
                .collect::<Vec<_>>(),
            ["Off", "4×"]
        );
        // 2560 texels: 4× scale (2560 wide at 4:3) fits, nothing larger exists.
        let scale = rows.iter().find(|row| row.key == "scale").unwrap();
        assert_eq!(scale.choices.len(), 4);

        let mut limited = host();
        let gpu = limited.gpu.as_mut().unwrap();
        gpu.anisotropy = false;
        gpu.samples = vec![1];
        gpu.max_texture_size = 1_400;
        gpu.surface.vsync_off = false;
        limited.software.vsync_off = false;
        let rows = super::rows(&global(json!({})), &Edits::new(), &limited, &[]);
        assert!(!keys(&rows).contains(&"msaa"));
        assert!(!keys(&rows).contains(&"anisotropy"));
        let scale = rows.iter().find(|row| row.key == "scale").unwrap();
        assert_eq!(scale.choices.len(), 2, "1× and 2× fit 1400 texels");
        let vsync = rows.iter().find(|row| row.key == "vsync").unwrap();
        assert_eq!(vsync.choices.len(), 2, "no Off");

        // Software only: the GPU-only settings go away.
        let software = Capabilities {
            upscaler: Upscaler::Fsr1,
            gpu: None,
            software: Surface {
                vsync_on: true,
                vsync_off: true,
            },
        };
        let rows = super::rows(
            &global(json!({})),
            &Edits::new(),
            &software,
            &["Pack".into()],
        );
        assert_eq!(
            keys(&rows),
            [
                "renderer",
                "display_fit",
                "display_filter",
                "display_widescreen",
                "vsync",
                "frame_pacing",
            ]
        );
    }

    #[test]
    fn dependent_rows_follow_the_pending_selection() {
        let edits = Edits::from([
            ("display_filter".into(), Some(json!("spatial"))),
            ("display_widescreen".into(), Some(json!("auto"))),
        ]);
        let rows = rows(
            &global(json!({})),
            &edits,
            &host(),
            &["Pack".into(), "bad name".into()],
        );
        let keys = keys(&rows);
        assert!(keys.contains(&"widescreen_hud"));
        let sharpness = rows.iter().find(|row| row.key == "sharpness").unwrap();
        assert_eq!(sharpness.selected_label, "0.50");
        let filter = rows.iter().find(|row| row.key == "display_filter").unwrap();
        assert!(filter.pending);
        let pack = rows.iter().find(|row| row.key == "texture_pack").unwrap();
        assert_eq!(
            pack.choices
                .iter()
                .map(|(_, name)| name.as_str())
                .collect::<Vec<_>>(),
            ["Off", "Pack"]
        );
    }

    #[test]
    fn spatial_is_named_after_what_runs() {
        let shown = |picture, output| Some(Shown { picture, output });
        let small = shown([640, 456], [1440, 1080]);
        let equal = shown([1440, 1080], [1440, 1080]);
        let wide = shown([1920, 912], [1440, 1080]);
        let tall = shown([640, 1368], [1440, 1080]);
        let metal = Upscaler::MetalFx { available: true };
        let old_mac = Upscaler::MetalFx { available: false };
        for (upscaler, name) in [
            (metal, "MetalFX Spatial"),
            (old_mac, "MetalFX Spatial"),
            (Upscaler::Fsr1, "FSR 1.0 upscaling"),
            (Upscaler::Own, "Spatial upscaling"),
        ] {
            for sizes in [None, small, equal, wide, tall] {
                assert_eq!(spatial(upscaler, sizes).0, name);
            }
        }
        for upscaler in [metal, Upscaler::Fsr1, Upscaler::Own] {
            assert_eq!(spatial(upscaler, None).1, None);
            assert_eq!(spatial(upscaler, small).1, None);
        }
        for sizes in [None, small, equal, wide, tall] {
            let note = spatial(old_mac, sizes).1.unwrap();
            assert!(note.starts_with("Sharp smooth is used instead: MetalFX needs macOS 13"));
        }
        for sizes in [equal, wide, tall] {
            let note = spatial(metal, sizes).1.unwrap();
            assert!(note.starts_with("Sharp smooth is used instead: the picture is already"));
        }
        for upscaler in [Upscaler::Fsr1, Upscaler::Own] {
            for sizes in [wide, tall] {
                let note = spatial(upscaler, sizes).1.unwrap();
                assert!(note.starts_with("Smooth is used instead: the picture is larger"));
            }
            assert!(
                spatial(upscaler, equal)
                    .1
                    .unwrap()
                    .starts_with("Not needed")
            );
        }
    }

    #[test]
    fn the_filter_row_follows_the_back_end() {
        for (upscaler, name, sharpness, noted) in [
            (
                Upscaler::MetalFx { available: true },
                "MetalFX Spatial",
                false,
                false,
            ),
            (
                Upscaler::MetalFx { available: false },
                "MetalFX Spatial",
                false,
                true,
            ),
            (Upscaler::Fsr1, "FSR 1.0 upscaling", true, false),
            (Upscaler::Own, "Spatial upscaling", true, false),
        ] {
            let capabilities = Capabilities { upscaler, ..host() };
            let row = |settings: Value| {
                let rows = rows(&global(settings), &Edits::new(), &capabilities, &[]);
                let sharpness = rows.iter().any(|row| row.key == "sharpness");
                let filter = rows.into_iter().find(|row| row.key == "display_filter");
                (filter.unwrap(), sharpness)
            };
            // The value saved by earlier versions.
            let (filter, sharpens) = row(json!({"display_filter": "spatial"}));
            assert_eq!(filter.selected, "spatial");
            assert_eq!(filter.selected_label, name);
            assert_eq!(filter.note.is_some(), noted);
            assert_eq!(sharpens, sharpness);
            assert!(
                filter
                    .choices
                    .contains(&(json!("spatial"), name.to_owned()))
            );
            assert!(
                filter
                    .choices
                    .iter()
                    .all(|(_, name)| !name.is_empty() && name != "Spatial")
            );
            // Another filter: the choice keeps its name and nothing is said about it.
            let (filter, sharpens) = row(json!({"display_filter": "nearest"}));
            assert!(
                filter
                    .choices
                    .contains(&(json!("spatial"), name.to_owned()))
            );
            assert_eq!((filter.note, sharpens), (None, false));
        }
    }

    #[test]
    fn edit_errors_block_vsync_on_with_immediate_pacing() {
        let edits = Edits::from([
            ("vsync".into(), Some(json!("on"))),
            ("frame_pacing".into(), Some(json!("immediate"))),
        ]);
        assert!(edit_error(&global(json!({})), &edits, &host()).is_some());
        assert!(edit_error(&global(json!({})), &Edits::new(), &host()).is_none());
    }

    #[test]
    fn migration_preserves_existing_values_and_completes_once() {
        let mut settings = json!({"scale": 1, "unknown": 5});
        let legacy = json!({"gpu": true, "scale": 3, "msaa": 4, "anisotropy": 3});
        migrate(&mut settings, &legacy);
        assert_eq!(
            settings,
            json!({
                "renderer": "gpu", "scale": 1, "msaa": 4, "unknown": 5,
                "display_preferences_migrated": true
            })
        );
        migrate(&mut settings, &json!({"scale": 4, "texture_dump": true}));
        assert_eq!(settings["scale"], 1);
        assert!(settings.get("texture_dump").is_none());
    }

    #[test]
    fn effective_options_use_precedence_and_keep_saved_requests() {
        let id = Identity {
            disc_id: "TEST01".into(),
            disc_number: 1,
            revision: 2,
        };
        let mut settings = json!({
            "scale": 3, "vsync": "on",
            "display_overrides": [
                {"disc_id": "TEST01", "disc_number": 1, "revision": 2, "display": {"scale": 2}},
                {"disc_id": "TEST01", "disc_number": "1", "revision": 2, "display": {"scale": 2}},
                {"disc_id": "TEST01", "disc_number": 1, "revision": 2, "future": true,
                    "display": {"msaa": 8, "scale": 5, "display_widescreen": "auto"}}
            ]
        });
        let config = select(&json!({"scale": 4}), |_| {});
        let flags = select(&json!({"frame_pacing": "immediate"}), |_| {});
        let mut invalid = Vec::new();
        let selected = Preferences::read(&settings, config, flags, Some(&id), |key| {
            invalid.push(key.to_owned())
        })
        .resolve(&host());
        assert_eq!(invalid, ["scale"]);
        assert_eq!(selected["scale"].source, Source::Config);
        assert_eq!(selected["scale"].requested, 4);
        assert_eq!(selected["scale"].effective, 3);
        assert_eq!(selected["msaa"].effective, 4);
        assert_eq!(selected["vsync"].effective, "default");
        assert_eq!(selected["frame_pacing"].source, Source::Flag);
        assert_eq!(selected["frame_pacing"].effective, "immediate");

        let edit = Edits::from([("display_widescreen".into(), None)]);
        update(&mut settings, Some(&id), &edit);
        let rows = settings["display_overrides"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["disc_number"], "1");
        assert_eq!(rows[1]["display"], json!({"msaa": 8, "scale": 5}));
        assert_eq!(rows[1]["future"], true);

        let selected =
            Preferences::read(&settings, Values::new(), Values::new(), Some(&id), |_| {})
                .resolve(&host());
        assert_eq!(selected["scale"].effective, 3);
        assert_eq!(selected["display_widescreen"].effective, "off");
        assert_eq!(selected["vsync"].effective, "on");
    }
}
