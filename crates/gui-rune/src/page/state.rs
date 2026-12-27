//! The browser shell's JSON boundary. Both the library and a running title supply
//! the sections they support. Only the adapter knows the page's hook names.
use super::{PageLink, Value, json};
use crate::panels::{Action, Content, Kind, Pad};
use alchemii_gui::calibration::{CalibrationScreen, CalibrationStage};
use serde::Deserialize;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct GameState {
    pub console: String,
    /// The running title's name.
    pub title: String,
    remotes: RemotesState,
    pads: Option<Vec<PadInfo>>,
    learning: Option<Learning>,
    phone: Option<PhoneState>,
    storage: StorageState,
    downloads: Downloads,
    pub calibration: CalibrationView,
    pub calibration_items: Vec<(String, String)>,
    /// When each save-state slot was saved (Unix milliseconds); none until the page has
    /// save states (spec 06e section 4).
    pub save_states: Option<Vec<Option<u64>>>,
    /// Changes with the slots and their pictures.
    pub state_pictures: u64,
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RemotesState {
    extensions: Vec<String>,
    swing_strength: Option<f64>,
}
#[derive(Deserialize)]
struct PadInfo {
    slot: u32,
    id: String,
    standard: bool,
    learned: bool,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Learning {
    prompt: String,
    done: bool,
    message: Option<String>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct PhoneState {
    available: bool,
    url: Option<String>,
    peers: Vec<Peer>,
}
#[derive(Deserialize)]
struct Peer {
    slot: u8,
    name: String,
    via: String,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct StorageState {
    enabled: bool,
    persistent: bool,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Downloads {
    recording: bool,
    report: bool,
    capture: bool,
}
#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct CalibrationView {
    stage: String,
    prompt: Option<String>,
    status: Option<String>,
    target: Option<[f64; 2]>,
    automatic: bool,
    markable: bool,
}

impl CalibrationView {
    pub fn screen(&self) -> Option<CalibrationScreen> {
        let stage = match self.stage.as_str() {
            "" | "closed" => return None,
            "first" | "second" => CalibrationStage::Sampling,
            "preview" => CalibrationStage::Preview,
            "mark_ready" => CalibrationStage::MarkReady,
            "marking" => CalibrationStage::Marking,
            "probing" => CalibrationStage::Probing,
            "saved" => CalibrationStage::Saved,
            "failed" => CalibrationStage::Failed,
            _ => CalibrationStage::Invalid,
        };
        Some(CalibrationScreen {
            stage,
            prompt: self.prompt.clone().unwrap_or_default(),
            status: self.status.clone().unwrap_or_default(),
            automatic: self.automatic,
            markable: self.markable,
            target: self.target,
            // The page retains the picture, reticle and sampling surface at the game's aspect.
            picture: [0.; 4],
            mark: None,
        })
    }
}

/// Live samples are read only on the device pages. Menu navigation still uses the
/// platform's existing event stream.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Inputs {
    pads: Vec<Vec<f32>>,
    remotes: Vec<RemoteInput>,
}
#[derive(Deserialize)]
struct RemoteInput {
    slot: u8,
    source: String,
    buttons: u16,
}

impl GameState {
    pub fn read(page: &dyn PageLink) -> Result<Self, String> {
        serde_json::from_value(page.call("state", Value::Null)?).map_err(|e| e.to_string())
    }
    pub fn offers(&self, kind: Kind) -> bool {
        match kind {
            Kind::Phones => self
                .phone
                .as_ref()
                .is_some_and(|p| p.available || self.console.is_empty()),
            Kind::Motion => self.console == "wii",
            Kind::Pads => self.pads.is_some(),
            Kind::Storage => self.storage.enabled,
            Kind::Downloads => {
                self.downloads.recording || self.downloads.capture || self.downloads.report
            }
            _ => false,
        }
    }
    pub fn panel(&self, page: &dyn PageLink, kind: Kind) -> Result<Content, String> {
        let inputs: Inputs = if matches!(kind, Kind::Phones | Kind::Pads) {
            page.call("inputs", Value::Null)
                .ok()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default()
        } else {
            Inputs::default()
        };
        let files = &self.downloads;
        Ok(match kind {
            Kind::Phones => {
                let phone = self.phone.as_ref().ok_or("No pairing room.")?;
                Content::Phones {
                    available: phone.available,
                    url: phone.url.clone().unwrap_or_default(),
                    peers: phone
                        .peers
                        .iter()
                        .map(|p| {
                            let pressed = inputs
                                .remotes
                                .iter()
                                .any(|r| r.source == "phone" && r.slot == p.slot && r.buttons != 0);
                            format!(
                                "P{}    {}   ·   {}{}",
                                p.slot + 1,
                                p.name,
                                p.via,
                                if pressed { "   ●" } else { "" }
                            )
                        })
                        .collect(),
                }
            }
            Kind::Motion => Content::Motion {
                extensions: std::array::from_fn(|i| {
                    Some(
                        self.remotes
                            .extensions
                            .get(i)
                            .is_some_and(|v| v == "nunchuk"),
                    )
                }),
                strength: (self.remotes.swing_strength.unwrap_or(1.) * 10.)
                    .round()
                    .clamp(5., 20.) as u8,
            },
            Kind::Pads => {
                let devices = self
                    .pads
                    .iter()
                    .flatten()
                    .filter(|pad| !pad.standard || pad.learned)
                    .map(|pad| Pad {
                        slot: pad.slot,
                        name: pad.id.clone(),
                        learned: pad.learned,
                    })
                    .collect();
                let (prompt, message) = match &self.learning {
                    Some(learning) if learning.done => (String::new(), learning.prompt.clone()),
                    Some(learning) => (
                        learning.prompt.clone(),
                        learning.message.clone().unwrap_or_default(),
                    ),
                    None => {
                        let active = inputs
                            .pads
                            .iter()
                            .position(|pad| pad.iter().any(|v| v.abs() > 0.6));
                        (
                            String::new(),
                            active.map_or_else(String::new, |n| {
                                format!("Input from gamepad {}", n + 1)
                            }),
                        )
                    }
                };
                Content::Pads {
                    devices,
                    prompt,
                    message,
                }
            }
            Kind::Storage => Content::Storage {
                persistent: self.storage.persistent,
                restart: !self.console.is_empty(),
            },
            Kind::Downloads => Content::Downloads {
                recording: files.recording,
                report: files.report,
                capture: files.capture,
            },
            _ => return Err("Page unavailable.".into()),
        })
    }
}

pub(super) fn perform(page: &dyn PageLink, action: Action) -> Result<(), String> {
    let (name, arg) = match action {
        Action::Learn(slot) => ("learn", json!({"action":"start","slot":slot})),
        Action::Skip => ("learn", json!({"action":"skip"})),
        Action::Cancel => ("learn", json!({"action":"cancel"})),
        Action::Forget(slot) => ("learn", json!({"action":"forget","slot":slot})),
        Action::Extension(slot, on) => (
            "setExtension",
            json!({"slot":slot,"kind":if on {"nunchuk"}else{"none"}}),
        ),
        Action::Swing(strength) => ("setSwing", json!({"strength":f64::from(strength)/10.})),
        Action::Recording => ("saveRecording", Value::Null),
        Action::Report => ("saveReport", Value::Null),
        Action::Capture => ("capture", Value::Null),
        Action::Export => ("exportStorage", Value::Null),
        Action::Import => ("importStorage", Value::Null),
        _ => return Err("Action unavailable.".into()),
    };
    page.call(name, arg).map(|_| ())
}
