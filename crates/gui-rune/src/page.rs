//! The shell's views over a browser page (docs/rune-gui-rust.md, slice 6): [`WebMenu`], the
//! home menu's [`Menu`] on the site's page, and [`WebGame`], the HOME screen and stats overlay
//! on the canvas stacked over a title's game canvas. Both talk to the page only through a
//! [`PageLink`]: JSON calls answered synchronously from the page's caches (`web.rs` binds it
//! to `globalThis.alchemiiShell`; the tests bind it to a recorder).

mod state;

use crate::art::{Art, Picture};
use crate::controllers::DsuData;
use crate::home_screen::{self, HomeScreen, Shell};
use crate::host::dsu::{DsuServerConfig, DsuServerStatus};
use crate::host::{HostCommand, Navigate, SessionStats};
use crate::menu::{Menu, Poll, Tile};
use crate::overlay::{self, Meter, Overlay};
use crate::panels::{Action, Content, Kind};
use crate::settings::{Data, Disc, Offered, Sound};
use alchemii_gui::calibration::{CalibrationAction, CalibrationScreen};
use alchemii_gui::controls::Controls;
use alchemii_gui::display::{
    Capabilities, Edits, Gpu, Preferences, Shown, Surface, Upscaler, Values,
};
use alchemii_gui::pads::{PadButton, PadNavigation};
use rune::{AppSpec, Cx, El, ImageCache, Key, KeyEvent, Pixels, Tx, Waker, el};
use serde_json::{Value, json};
use state::GameState;
use std::rc::Rc;

/// The page side of the message boundary.
pub trait PageLink: 'static {
    /// Calls the page's `name` with `arg` (null for none); the page's error as `Err`.
    fn call(&self, name: &str, arg: Value) -> Result<Value, String>;
}

/// The browser's pages: Display (with Performance pacing), Sound, Overlay, Controls (through
/// `Menu::controls`) and one DSU server, which `alchemii serve`'s relay reaches; the browser
/// has no disc cache.
const OFFERED: Offered = Offered {
    display: true,
    sound: true,
    overlay: true,
    dsu: true,
    disc: false,
    phone: false,
    pacing: true,
};

/// The home menu's platform side in the browser.
pub struct WebMenu {
    state: GameState,
    page: Rc<dyn PageLink>,
    pads: Pads,
    running: bool,
}

impl WebMenu {
    pub fn new(page: Rc<dyn PageLink>) -> Self {
        WebMenu {
            state: GameState::default(),
            page,
            pads: Pads::default(),
            running: false,
        }
    }

    fn call(&self, name: &str, arg: Value) -> Result<Value, String> {
        self.page.call(name, arg)
    }

    fn done(&self, name: &str, arg: Value) -> Result<(), String> {
        self.page.call(name, arg).map(|_| ())
    }
}

/// The page's controllers through the desktop's own menu mapping (`alchemii_gui::pads`): the
/// page reads the Gamepad API with its bindings and learned mappings and passes each pad's
/// inputs in the bindings' order.
#[derive(Default)]
pub(crate) struct Pads {
    navigation: PadNavigation,
    home: PadButton,
    epoch: Option<rune::time::Instant>,
}

impl Pads {
    /// The navigation for one sample (`[[a, b, x, …], …]`), and whether HOME was pressed.
    pub(crate) fn step(&mut self, samples: &Value) -> (Vec<Navigate>, bool) {
        let samples: Vec<Vec<f32>> = samples
            .as_array()
            .into_iter()
            .flatten()
            .map(|pad| {
                pad.as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| v.as_f64().unwrap_or(0.0) as f32)
                    .collect()
            })
            .collect();
        let epoch = *self.epoch.get_or_insert_with(rune::time::Instant::now);
        let home = self
            .home
            .pressed(samples.iter().map(Vec::as_slice), alchemii_gui::pads::HOME);
        let steps = self
            .navigation
            .step(samples.iter().map(Vec::as_slice), epoch.elapsed())
            .into_iter()
            .map(crate::host::pad_step)
            .collect();
        (steps, home)
    }
}

impl Menu for WebMenu {
    fn has_folders(&self) -> bool {
        false
    }
    fn save_list(&mut self) -> Result<Option<crate::menu::save_data::List>, String> {
        self.state = GameState::read(self.page.as_ref())?;
        Ok(None)
    }

    fn offers(&self, kind: Kind) -> bool {
        self.state.offers(kind)
    }
    fn panel(&mut self, kind: Kind) -> Result<Content, String> {
        self.state = GameState::read(self.page.as_ref())?;
        self.state.panel(self.page.as_ref(), kind)
    }
    fn panel_action(&mut self, _: Kind, action: Action) -> Result<String, String> {
        state::perform(self.page.as_ref(), action)?;
        Ok(String::new())
    }
    fn tiles(&mut self) -> Vec<Tile> {
        let list = self.call("tiles", Value::Null).unwrap_or_default();
        list.as_array()
            .into_iter()
            .flatten()
            .map(|tile| Tile {
                key: text(tile, "key"),
                name: text(tile, "name"),
                detail: text(tile, "detail"),
                banner: tile["banner"].as_array().map(|bytes| {
                    bytes
                        .iter()
                        .map(|byte| byte.as_u64().unwrap_or(0) as u8)
                        .collect()
                }),
                last_played: tile["lastPlayed"].as_u64(),
                play_seconds: tile["playSeconds"].as_u64().unwrap_or(0),
                unavailable: tile["unavailable"].as_str().map(str::to_owned),
                needs_build: false,
                kept_place: tile["keptPlace"].as_bool().unwrap_or(false),
                ..Default::default()
            })
            .collect()
    }

    fn play(&mut self, key: &str) -> Result<(), String> {
        self.done("play", json!(key))
    }

    fn fresh_starts(&self) -> bool {
        self.call("freshStarts", Value::Null)
            .is_ok_and(|value| value == Value::Bool(true))
    }

    fn add(&mut self, _: Vec<std::path::PathBuf>) -> Result<(), String> {
        // Browser files have no paths: they come through `pick` and the page's drop handler.
        Err("Choose the game file with Add a game, or drop it on the page.".into())
    }

    fn pick(&mut self) -> bool {
        self.call("pick", Value::Null).is_ok()
    }

    fn remove(&mut self, key: &str) -> Result<(), String> {
        self.done("remove", json!(key))
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["iso", "gcm", "wad"]
    }

    fn empty_text(&self) -> &'static str {
        "No games on this site yet. Build one with alchemii build --site, then add its disc here."
    }

    fn poll(&mut self) -> Poll {
        let news = self.call("poll", Value::Null).unwrap_or_default();
        Poll {
            changed: news["changed"].as_bool().unwrap_or(false),
            running: false,
            playing: news["playing"].as_bool().unwrap_or(false),
            #[cfg(not(target_arch = "wasm32"))]
            game_window: Default::default(),
            busy: news["busy"].as_str().map(str::to_owned),
            messages: news["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|line| line.as_str().map(str::to_owned))
                .collect(),
        }
    }

    fn folders(&self) -> Vec<String> {
        vec!["Games you add are kept in this browser's storage.".into()]
    }

    fn running_settings(&self) -> Option<crate::settings::RunningSettings> {
        self.running.then(|| {
            let picture = self
                .call("pictureSize", Value::Null)
                .ok()
                .and_then(|value| {
                    Some([
                        usize::try_from(value[0].as_u64()?).ok()?,
                        usize::try_from(value[1].as_u64()?).ok()?,
                    ])
                });
            let shown = self
                .call("pictureShown", Value::Null)
                .ok()
                .and_then(|value| {
                    let size = |at: usize| u32::try_from(value[at].as_u64()?).ok();
                    Some(Shown {
                        picture: [size(0)?, size(1)?],
                        output: [size(2)?, size(3)?],
                    })
                });
            crate::settings::RunningSettings {
                picture,
                shown,
                is_wii: self.state.console == "wii",
                ..Default::default()
            }
        })
    }

    fn settings(&mut self) -> Result<Data, String> {
        self.state = GameState::read(self.page.as_ref()).unwrap_or_default();
        let page = self.call("settings", Value::Null)?;
        let global = &page["display"];
        let identity = serde_json::from_value(page["identity"].clone()).ok();
        let mut display = Preferences::read(
            global,
            Values::new(),
            Values::new(),
            identity.as_ref(),
            |_| {},
        );
        if let Some(overrides) = global["display_overrides"].as_array()
            && let Some(identity) = &identity
            && let Some(pacing) = overrides
                .iter()
                .rev()
                .find(|row| {
                    row["disc_id"] == identity.disc_id
                        && row["disc_number"] == identity.disc_number
                        && row["revision"] == identity.revision
                })
                .and_then(|row| row["display"].get("pacing"))
        {
            display.disc.insert("pacing".into(), pacing.clone());
        }
        // Performance pacing is a browser key the shared model doesn't carry (spec 04c).
        if let Some(pacing) = global.get("pacing") {
            display.global.insert("pacing".into(), pacing.clone());
        }
        let gpu = page["capabilities"].as_object().map(|gpu| Gpu {
            max_texture_size: gpu
                .get("maxTextureSize")
                .and_then(Value::as_u64)
                .map_or(8192, |size| size as u32),
            samples: gpu
                .get("samples")
                .and_then(Value::as_array)
                .map(|samples| {
                    samples
                        .iter()
                        .filter_map(|n| n.as_u64().map(|n| n as u32))
                        .collect()
                })
                .unwrap_or_else(|| vec![1]),
            anisotropy: true,
            // The browser owns canvas synchronization: no VSync choice (06 §1.1).
            surface: Surface::default(),
        });
        Ok(Data {
            display,
            capabilities: Capabilities {
                upscaler: Upscaler::Own,
                gpu,
                software: Surface::default(),
            },
            packs: Vec::new(),
            sound: Sound {
                volume: page["sound"]["volume"].as_f64().map_or(1.0, |v| v as f32),
                mute: page["sound"]["mute"].as_bool().unwrap_or(false),
            },
            overlay: Overlay::from_value(page.get("overlay")),
            dsu: DsuData {
                servers: page.get("dsu").and_then(web_dsu).into_iter().collect(),
                problems: Vec::new(),
                overridden: false,
            },
            disc: Disc::default(),
            offered: Offered {
                dsu: page.get("dsu").is_some(),
                ..OFFERED
            },
        })
    }

    fn save_display(&mut self, edits: &Edits) -> Result<(), String> {
        self.save_display_for(edits, false)
    }

    fn save_display_for(&mut self, edits: &Edits, all_games: bool) -> Result<(), String> {
        let inherit: Vec<_> = edits
            .iter()
            .filter_map(|(key, value)| value.is_none().then_some(key))
            .collect();
        let edits: serde_json::Map<String, Value> = edits
            .iter()
            .map(|(key, value)| (key.clone(), value.clone().unwrap_or(Value::Null)))
            .collect();
        if self.running {
            self.done(
                "saveDisplay",
                json!({
                    "edits": edits,
                    "inherit": inherit,
                    "allGames": all_games
                }),
            )
        } else {
            self.done("saveDisplay", Value::Object(edits))
        }
    }

    fn save_sound(&mut self, sound: Sound) -> Result<(), String> {
        self.done(
            "saveSound",
            json!({ "volume": (f64::from(sound.volume) * 100.).round() / 100., "mute": sound.mute }),
        )
    }

    fn save_overlay(&mut self, overlay: &Overlay) -> Result<(), String> {
        self.done("saveOverlay", overlay.to_value())
    }

    fn save_disc(&mut self, _: Disc) -> Result<(), String> {
        Err("The browser has no disc cache settings.".into())
    }

    /// The page's relay follows one server; the next title connects to it.
    fn save_dsu(&mut self, servers: &[DsuServerConfig]) -> Result<(), String> {
        if servers.len() > 1 {
            return Err("The browser relays one DSU server: remove the others first.".into());
        }
        self.done("saveDsu", servers.first().map_or(Value::Null, dsu_web))
    }

    fn controls(&mut self) -> Result<Controls, String> {
        Ok(Controls::read(&self.call("controls", Value::Null)?))
    }

    fn save_controls(&mut self, controls: &Controls) -> Result<(), String> {
        let mut config = serde_json::Map::new();
        controls.write(&mut config);
        self.done("saveControls", Value::Object(config))
    }

    fn sources(&mut self) -> crate::ports::Sources {
        let Ok(value) = self.call("sources", Value::Null) else {
            return crate::ports::Sources::default();
        };
        let gamepads = value["gamepads"]
            .as_array()
            .map(|pads| {
                pads.iter()
                    .map(|pad| {
                        pad["name"]
                            .as_str()
                            .map(|name| alchemii_gui::ports::Gamepad {
                                name: name.to_owned(),
                                guid: String::new(),
                                motion: false,
                            })
                    })
                    .collect()
            })
            .unwrap_or_default();
        crate::ports::Sources {
            gamepads,
            keyboard: value["keyboard"] != false,
            real_remotes: [false; 4],
            real_remote_support: value["hid"] == true,
            phones: (value["phones"] == true).then_some([false; 4]),
            extensions: [None; 4],
            motion_plus_override: [false; 4],
        }
    }

    fn dsu_status(&mut self) -> Vec<DsuServerStatus> {
        Vec::new()
    }

    /// Null from the page while a game runs or without the Gamepad API.
    fn pads(&mut self) -> Option<Vec<Navigate>> {
        let samples = self.call("pads", Value::Null).ok()?;
        if !samples.is_array() {
            return None;
        }
        Some(self.pads.step(&samples).0)
    }
}

/// The page's DSU preferences (`dsu-host.mjs`: one `host:port` address, four slots) as the
/// shared server configuration; None while no address is saved.
fn web_dsu(saved: &Value) -> Option<DsuServerConfig> {
    use crate::host::dsu::{DsuExtension, DsuPointerMode, DsuTargetKind, TouchBounds};
    let address = saved["address"].as_str()?.trim();
    if address.is_empty() {
        return None;
    }
    let mut server = DsuServerConfig::default();
    match address.rsplit_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok() => {
            server.host = host.trim_matches(['[', ']']).to_owned();
            server.port = port.parse().unwrap_or(server.port);
        }
        _ => server.host = address.to_owned(),
    }
    for (n, slot) in server.slots.iter_mut().enumerate() {
        let row = &saved["slots"][n];
        slot.enabled = row["enabled"].as_bool() != Some(false);
        slot.target.kind = if row["target"] == "gamecube" {
            DsuTargetKind::GameCube
        } else {
            DsuTargetKind::WiiRemote
        };
        slot.target.player = row["player"].as_u64().map_or(n as u8, |p| p.min(3) as u8) + 1;
        slot.extension = match row["extension"].as_str() {
            Some("nunchuk") => DsuExtension::Nunchuk,
            Some("classic") => DsuExtension::Classic,
            _ => DsuExtension::None,
        };
        slot.motion.enabled = row["motion"].as_bool() != Some(false);
        slot.motion.calibration_sign = if row["sign"].as_i64() == Some(-1) {
            -1
        } else {
            1
        };
        slot.motion.other_landscape_side = row["turned"].as_bool() == Some(true);
        slot.pointer.mode = match row["pointer"].as_str() {
            Some("gyro") => DsuPointerMode::Gyro,
            Some("touch") => DsuPointerMode::Touch,
            _ => DsuPointerMode::Off,
        };
        slot.pointer.sensitivity = row["sensitivity"].as_f64().map_or(1.0, |v| v as f32);
        slot.pointer.invert_x = row["invertX"].as_bool() == Some(true);
        slot.pointer.invert_y = row["invertY"].as_bool() == Some(true);
        slot.pointer.touch_bounds = row["touchBounds"].as_array().and_then(|b| {
            let n = |i: usize| b.get(i)?.as_u64().map(|v| v.min(65535) as u16);
            Some(TouchBounds {
                min_x: n(0)?,
                min_y: n(1)?,
                max_x: n(2)?,
                max_y: n(3)?,
            })
        });
    }
    Some(server)
}

/// The shared server configuration in the page's DSU preferences' shape.
fn dsu_web(server: &DsuServerConfig) -> Value {
    use crate::host::dsu::{DsuExtension, DsuPointerMode, DsuTargetKind};
    let slots: Vec<Value> = server
        .slots
        .iter()
        .map(|slot| {
            json!({
                "enabled": slot.enabled,
                "target": if slot.target.kind == DsuTargetKind::GameCube { "gamecube" } else { "remote" },
                "player": slot.target.player.clamp(1, 4) - 1,
                "extension": match slot.extension {
                    DsuExtension::None => "page",
                    DsuExtension::Nunchuk => "nunchuk",
                    DsuExtension::Classic => "classic",
                },
                "motion": slot.motion.enabled,
                "sign": slot.motion.calibration_sign,
                "turned": slot.motion.other_landscape_side,
                "pointer": match slot.pointer.mode {
                    DsuPointerMode::Off => "off",
                    DsuPointerMode::Gyro => "gyro",
                    DsuPointerMode::Touch => "touch",
                },
                "sensitivity": slot.pointer.sensitivity,
                "invertX": slot.pointer.invert_x,
                "invertY": slot.pointer.invert_y,
                "touchBounds": slot.pointer.touch_bounds.map(|b| [b.min_x, b.min_y, b.max_x, b.max_y]),
            })
        })
        .collect();
    let host = if server.host.contains(':') {
        format!("[{}]", server.host)
    } else {
        server.host.clone()
    };
    json!({ "address": format!("{host}:{}", server.port), "slots": slots })
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

/// The overlay canvas over a running title (the desktop game window's HOME half).
pub struct WebGame {
    state: GameState,
    refreshed: Option<rune::time::Instant>,
    calibration: Option<CalibrationScreen>,
    page: Rc<dyn PageLink>,
    pub(crate) home: Option<HomeScreen>,
    status: String,
    /// What the page says while HOME is closed.
    notice: crate::notice::Notice,
    art: Option<(ImageCache, Art)>,
    overlay: Overlay,
    meter: Meter,
    /// The page's field count, for the overlay's pictures per second.
    fields: u64,
    /// The page's previous (fields, seconds) sample, for fields per second.
    last: Option<(u64, f64)>,
    pads: Pads,
    /// The home page's controller pages, while HOME shows them.
    settings: Option<crate::settings::Settings>,
    focus: crate::focus::Focus<WebGame>,
    /// The saved settings, through the same page calls the home page answers.
    store: WebMenu,
    /// The page keeps controller settings (the Controllers pages can open).
    controls: bool,
}

impl Shell for WebGame {
    fn home(&self) -> Option<&HomeScreen> {
        self.home.as_ref()
    }

    fn home_mut(&mut self) -> Option<&mut HomeScreen> {
        self.home.as_mut()
    }

    fn toggle_home(&mut self) {
        let open = self.home.is_none();
        if !open
            && self
                .home
                .as_ref()
                .and_then(|home| home.panel.as_ref())
                .is_some_and(|panel| panel.learning())
        {
            let _ = self.panel_action(Action::Cancel);
        }
        self.home = open.then(HomeScreen::default);
        self.focus.put(None);
        self.focus.hide();
        crate::cue::play(if open {
            crate::cue::Cue::HomeOpen
        } else {
            crate::cue::Cue::HomeClose
        });
        self.settings = None;
        if open {
            self.refresh();
            home_screen::read_quick(self);
        }
        // The Guide press that opened HOME doesn't close it again.
        self.pads.home.ignore_held();
        // HOME takes over a line that is still there.
        self.status = self.notice.take();
        self.command(HostCommand::Pause(open));
    }

    fn tools(&self) -> Vec<Kind> {
        [
            Kind::Phones,
            Kind::Motion,
            Kind::Pads,
            Kind::Storage,
            Kind::Downloads,
        ]
        .into_iter()
        .filter(|kind| self.state.offers(*kind))
        .collect()
    }
    fn panel(&self, kind: Kind) -> Result<Content, String> {
        self.state.panel(self.page.as_ref(), kind)
    }
    fn panel_action(&mut self, action: Action) -> Result<(), String> {
        state::perform(self.page.as_ref(), action)?;
        self.refresh();
        Ok(())
    }
    fn pointer_options(&self) -> (bool, bool) {
        (
            self.offers("reset-pointer-calibration"),
            self.offers("clear-automatic-calibration"),
        )
    }
    fn calibration(&self) -> (bool, bool) {
        (
            self.offers("calibrate-pointer"),
            self.offers("auto-calibrate-pointer"),
        )
    }
    fn show_error(&mut self, error: String) {
        self.status = error;
    }
    fn calibrate(&mut self, action: CalibrationAction) -> Result<(), String> {
        use CalibrationAction as A;
        let name = match action {
            A::Start => "start",
            A::StartAuto => "auto",
            A::Target(_) => "target",
            A::Save => "save",
            A::Undo => "undo",
            A::MarkStart => "mark",
            A::MarkCancel => "cancel-mark",
            A::Retry => "retry",
            A::Cancel => "cancel",
        };
        let point = if let A::Target(p) = action {
            Some(p)
        } else {
            None
        };
        self.page
            .call("calibrate", json!({"action":name,"point":point}))
            .map(|_| ())
    }
    fn command(&mut self, command: HostCommand) {
        let (name, slot) = match command {
            HostCommand::Pause(true) => ("pause", 0),
            HostCommand::Pause(false) => ("resume", 0),
            HostCommand::Reset => ("reset", 0),
            HostCommand::Menu => ("menu", 0),
            HostCommand::Quit => ("quit", 0),
            HostCommand::StartFresh => ("fresh", 0),
            HostCommand::SaveState(slot) => ("save", slot),
            HostCommand::LoadState(slot) => ("load", slot),
            HostCommand::Pointer(action) => {
                let name = match action {
                    crate::host::PointerAction::ResetCalibration => "reset",
                    crate::host::PointerAction::ClearAutomatic => "clear",
                    crate::host::PointerAction::RecenterDsu => return,
                };
                if let Err(error) = self.page.call("calibrate", json!({"action":name})) {
                    self.status = error;
                }
                return;
            }
            HostCommand::StopRecording => return,
            #[cfg(not(target_arch = "wasm32"))]
            HostCommand::SyncUntil(_)
            | HostCommand::SaveRecording
            | HostCommand::SetMotion { .. }
            | HostCommand::SetPose { .. }
            | HostCommand::ReloadSettings
            | HostCommand::ReloadControllers
            | HostCommand::DsuCalibrate { .. } => return,
        };
        if let Err(error) = self
            .page
            .call("command", json!({ "name": name, "slot": slot }))
        {
            self.status = error;
        }
    }

    fn save_states(&self) -> bool {
        self.state.save_states.is_some()
    }

    fn slots(&self) -> Vec<Option<u64>> {
        self.state.save_states.clone().unwrap_or_default()
    }

    fn slot_picture(&self, slot: u8) -> Option<Pixels> {
        let bytes = self.page.call("statePicture", json!(slot)).ok()?;
        let bytes: Vec<u8> = bytes
            .as_array()?
            .iter()
            .map(|byte| byte.as_u64().unwrap_or(0) as u8)
            .collect();
        let (cache, _) = self.art.as_ref()?;
        Some(cache.load(bytes).pixels().clone())
    }

    fn pictures_written(&self) -> u64 {
        self.state.state_pictures
    }

    fn controller_pages(&self) -> Vec<(&'static str, &'static str, crate::settings::Page)> {
        if self.controls {
            home_screen::CONTROLLER_PAGES.to_vec()
        } else {
            Vec::new()
        }
    }

    fn open_settings(&mut self, page: crate::settings::Page) {
        let mut settings = crate::settings::Settings::open(&mut self.store);
        settings.page = page;
        self.settings = Some(settings);
        self.status.clear();
    }

    fn game(&self) -> &str {
        &self.state.title
    }

    fn store(&mut self) -> (Option<&mut HomeScreen>, &mut dyn crate::settings::Store) {
        (self.home.as_mut(), &mut self.store)
    }
}

impl crate::focus::Focused for WebGame {
    fn focus(&self) -> &crate::focus::Focus<Self> {
        &self.focus
    }
}

impl crate::settings::Host for WebGame {
    fn settings(&self) -> Option<&crate::settings::Settings> {
        self.settings.as_ref()
    }

    fn settings_mut(&mut self) -> Option<&mut crate::settings::Settings> {
        self.settings.as_mut()
    }

    fn save_settings(&mut self) {
        if let Some(settings) = &mut self.settings {
            settings.save(&mut self.store);
            if settings.page == crate::settings::Page::Overlay && settings.error.is_none() {
                self.overlay = settings.overlay.clone();
            }
        }
    }

    fn offers(&self, kind: Kind) -> bool {
        matches!(kind, Kind::Storage | Kind::Downloads) && self.tools().contains(&kind)
    }

    fn open_panel(&mut self, kind: Kind) {
        let content = self.panel(kind);
        if let Some(home) = &mut self.home {
            home.panel = Some(crate::panels::Panel::new(kind, content));
        }
    }

    fn note(&mut self, text: String) {
        self.status = text;
    }

    fn status(&self) -> &str {
        &self.status
    }

    fn pic(&self, picture: Picture) -> El {
        match &self.art {
            Some((_, art)) => el().pixels(art.image(picture).pixels()),
            None => el(),
        }
    }

    fn subtitle(&self) -> &str {
        self.game()
    }

    fn players(&self) -> Option<Vec<crate::frame::Player>> {
        // As the game plays now, whatever the open page is changing.
        self.home.as_ref()?.quick.as_ref()?.shown_players()
    }

    fn leave(&mut self) {
        self.toggle_home();
    }

    fn close_settings(&mut self) {
        self.settings = None;
        home_screen::read_quick(self);
    }

    fn settings_back(&mut self) {
        home_screen::settings_back(self);
    }

    fn applies(&self) -> &'static str {
        "Saved ports and bindings apply now; extensions and DSU when the game next starts."
    }
}

impl WebGame {
    fn new(page: Rc<dyn PageLink>, overlay: Overlay) -> Self {
        let page_store = page.clone();
        WebGame {
            state: GameState::default(),
            refreshed: None,
            calibration: None,
            page,
            home: None,
            status: String::new(),
            notice: Default::default(),
            art: None,
            overlay,
            meter: Meter::new(0),
            fields: 0,
            last: None,
            pads: Pads::default(),
            settings: None,
            focus: crate::focus::Focus::default(),
            store: WebMenu {
                running: true,
                ..WebMenu::new(page_store.clone())
            },
            controls: page_store.call("controls", Value::Null).is_ok(),
        }
    }

    fn offers(&self, name: &str) -> bool {
        self.state
            .calibration_items
            .iter()
            .any(|(_, action)| action == name)
    }
    pub(crate) fn refresh(&mut self) {
        let Ok(state) = GameState::read(self.page.as_ref()) else {
            return;
        };
        self.refreshed = Some(rune::time::Instant::now());
        self.calibration = state.calibration.screen();
        if let Some(panel) = self.home.as_mut().and_then(|h| h.panel.as_mut()) {
            panel.update(state.panel(self.page.as_ref(), panel.kind));
        }
        self.state = state;
        if let Some(settings) = &mut self.settings {
            settings.refresh_running(&mut self.store);
        }
        let tools = self.tools();
        let calibration = self.calibration();
        let (reset, clear) = self.pointer_options();
        if let Some(home) = &mut self.home {
            home.calibration = calibration;
            home.clear_auto = clear;
            home.reset_pointer = reset;
            home.tools = tools;
        }
    }

    /// The page's figures twice a second (the machine worker's `stats` message).
    pub fn stats(&mut self, figures: &Value) -> bool {
        let fields = figures["fields"].as_u64().unwrap_or(self.fields);
        let elapsed = figures["elapsed"].as_f64().unwrap_or(0.0);
        let fields_per_second = match self.last {
            Some((before, at)) if elapsed > at => {
                (fields.saturating_sub(before)) as f64 / (elapsed - at)
            }
            _ => 0.0,
        };
        self.last = Some((fields, elapsed));
        self.fields = fields;
        let session = SessionStats {
            speed: figures["speed"].as_f64().unwrap_or(0.0),
            fields_per_second,
            field_ms: figures["fieldMs"].as_f64().unwrap_or(0.0),
            audio_ms: figures["audioMs"].as_f64().unwrap_or(0.0),
            fallback: figures["fallback"].as_f64().unwrap_or(0.0),
        };
        self.overlay.shown
            && self
                .meter
                .sample(rune::time::Instant::now(), fields, Some(session))
    }

    /// A key the page passes on; true when the shell took it (the overlay's shortcut).
    pub fn shortcut(&mut self, name: &str) -> bool {
        if self.home.is_some() || name != self.overlay.shortcut {
            return false;
        }
        self.overlay.shown = !self.overlay.shown;
        let _ = self.page.call("saveOverlay", self.overlay.to_value());
        true
    }
}

/// The overlay canvas's app; the page's overlay preferences come from `page`.
pub fn game_app(page: Rc<dyn PageLink>) -> rune::App<WebGame> {
    let overlay = Overlay::from_value(page.call("overlay", Value::Null).ok().as_ref());
    let mut spec = AppSpec::without_init("Alchemii", (640.0, 480.0), game_view);
    spec.setup = Some(game_setup);
    spec.poll = Some(|s: &mut WebGame, _, tx: &mut Tx| {
        if s.home.is_some() || s.calibration.is_some() {
            home_screen::tick(s, tx);
            let interval = std::time::Duration::from_millis(200);
            if let Some(last) = s.refreshed
                && last.elapsed() < interval
            {
                tx.wake_after(interval.saturating_sub(last.elapsed()));
                return false;
            }
            tx.wake_after(interval);
            s.refresh();
            return true;
        }
        s.notice.tick(true, tx)
    });
    spec.on_key = Some(game_key);
    spec.with_state(WebGame::new(page, overlay))
        .args(Vec::new())
}

fn game_setup(s: &mut WebGame, waker: Waker) {
    // The hook leaves standalone and fallback pages alone.
    let _ = s
        .page
        .call("htmlPanel", json!({"name":"phone","shown":false}));
    let cache = ImageCache::new(waker);
    let art = Art::load(&cache);
    s.art = Some((cache, art));
}

/// Keys that reach the overlay canvas itself (after a click on a HOME button). Keys elsewhere
/// on the page arrive through `game_navigate`.
fn game_key(s: &mut WebGame, event: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(screen) = &s.calibration
        && event.key == Key::Escape
    {
        s.calibration_action(crate::calibrate::escape(screen));
        return true;
    }
    if s.home.is_none() {
        return false;
    }
    if s.home.as_ref().is_some_and(|home| home.panel.is_none())
        && let Some(settings) = &mut s.settings
        && settings.keyed(&event.key)
    {
        return true;
    }
    let step = match event.key {
        Key::Escape if s.settings.is_some() || home_screen::asking(s) => Navigate::Back,
        Key::Escape | Key::Home => {
            s.toggle_home();
            return true;
        }
        Key::Left => Navigate::Left,
        Key::Right => Navigate::Right,
        Key::Up => Navigate::Up,
        Key::Down => Navigate::Down,
        Key::Enter => Navigate::Select,
        Key::Backspace => Navigate::Back,
        Key::PageUp => Navigate::PageLeft,
        Key::PageDown => Navigate::PageRight,
        _ => return false,
    };
    home_screen::navigate(s, step, tx);
    true
}

fn game_view(s: &WebGame, cx: &mut Cx<WebGame>) -> El {
    // Transparent where nothing is drawn: the game's canvas shows through, and clicks pass to
    // it (`click_through_empty`).
    crate::pointer::begin();
    crate::theme::follow(cx.system_dark());
    crate::clock::follow(cx);
    let mut root = el().key("window").w_full().h_full();
    let (w, h) = cx.window_size();
    // The overlay's settings page shows it as edited instead.
    let editing = s
        .settings
        .as_ref()
        .is_some_and(crate::settings::Settings::edits_overlay);
    if !editing && let Some(panel) = overlay::view(&s.overlay, &s.meter, w, h, [0.; 2]) {
        root = root.child(panel);
    }
    if let Some(screen) = &s.calibration {
        root = root.child(crate::calibrate::view::<WebGame>(screen, None, None, w, h));
    } else if s.home.is_some() {
        root = root.child(home_screen::view(s, w, h));
    } else {
        root = root.child(s.notice.view(&s.overlay, w, h, 0.));
    }
    crate::pointer::finish();
    root
}

impl WebGame {
    /// Opens or closes the HOME screen (the page's `game_home`).
    pub fn home_pressed(&mut self) {
        self.toggle_home();
    }

    pub fn navigate(&mut self, step: Navigate, tx: &mut Tx) {
        home_screen::navigate(self, step, tx);
    }

    /// The page's controllers while the HOME screen is open (the page sends them only then):
    /// they move through it, and HOME closes it.
    pub fn pads(&mut self, samples: &Value, tx: &mut Tx) {
        let (steps, home) = self.pads.step(samples);
        if self.home.is_none()
            || self
                .home
                .as_ref()
                .and_then(|h| h.panel.as_ref())
                .is_some_and(|p| p.learning())
        {
            return;
        }
        if home {
            self.toggle_home();
            return;
        }
        for step in steps {
            home_screen::navigate(self, step, tx);
        }
    }

    pub fn set_status(&mut self, line: String, tx: &mut Tx) {
        if self.home.is_some() {
            self.status = line;
        } else {
            self.notice.say(line);
            // The poll starts its time.
            tx.wake_after(std::time::Duration::ZERO);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rune::{Env, Runtime};
    use std::cell::RefCell;

    /// A page that answers from `answers` and records every call.
    #[derive(Default)]
    struct Recorder {
        answers: RefCell<serde_json::Map<String, Value>>,
        calls: RefCell<Vec<(String, Value)>>,
    }

    impl Recorder {
        fn answer(&self, name: &str, value: Value) {
            self.answers.borrow_mut().insert(name.into(), value);
        }

        /// The calls named `name` since the last look, in order.
        fn take(&self, name: &str) -> Vec<Value> {
            let mut calls = self.calls.borrow_mut();
            let (named, rest) = calls.drain(..).partition(|(n, _)| n == name);
            *calls = rest;
            named.into_iter().map(|(_, arg)| arg).collect()
        }
    }

    impl PageLink for Recorder {
        fn call(&self, name: &str, arg: Value) -> Result<Value, String> {
            self.calls.borrow_mut().push((name.into(), arg));
            let answer = self
                .answers
                .borrow()
                .get(name)
                .cloned()
                .unwrap_or(Value::Null);
            match answer.get("error").and_then(Value::as_str) {
                Some(error) => Err(error.into()),
                None => Ok(answer),
            }
        }
    }

    /// A frame after a change made from outside the app (the page's `game_*` calls arrive
    /// through `AppHandle::update`, which redraws).
    fn step<S: 'static>(rt: &mut Runtime<S>) {
        rt.invalidate();
        rt.frame(1.0 / 60.0);
    }

    pub(crate) fn shown<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(key) && !e.exiting)
    }

    fn home(page: &Rc<Recorder>) -> Runtime<crate::menu::State> {
        let (app, _) = crate::menu::app(Box::new(WebMenu::new(page.clone())));
        let mut rt = app.headless_runtime((1280.0, 800.0), Env::new(false, 2.0));
        rt.frame(0.0);
        rt
    }

    #[test]
    fn save_data_uses_the_browser_whole_library_actions() {
        let page = Rc::new(Recorder::default());
        page.answer(
            "state",
            json!({"storage":{"enabled":true,"persistent":true}}),
        );
        let mut rt = home(&page);
        for key in [
            "folders",
            "save-all-backup",
            "save-all-restore",
            "save-confirm",
        ] {
            assert!(shown(&rt, key), "missing {key}");
            rt.click(key);
            step(&mut rt);
        }
        assert_eq!(page.take("exportStorage"), [Value::Null]);
        assert_eq!(page.take("importStorage"), [Value::Null]);
    }

    #[test]
    fn the_home_menu_lists_the_pages_titles_and_starts_and_adds_through_the_page() {
        let page = Rc::new(Recorder::default());
        page.answer(
            "tiles",
            json!([
                {"key": "aa", "name": "Wii Sports", "detail": "Wii disc · RSPE01", "playSeconds": 75, "lastPlayed": 1_797_724_800, "keptPlace": true},
                {"key": "bb", "name": "Melee", "detail": "GameCube · GALE01", "unavailable": "Add its disc first"},
            ]),
        );
        let mut rt = home(&page);
        assert_eq!(rt.state.menu.tiles().len(), 2);
        // The first tile is Add a game; the page opens its own file picker.
        rt.click("slot0");
        step(&mut rt);
        assert_eq!(page.take("pick").len(), 1);
        rt.click("slot1");
        step(&mut rt);
        assert_eq!(page.take("play"), [json!("aa")]);
        // Its earlier place, on the game's page, starts through the page too.
        rt.update(|s, _| s.open_game(0));
        step(&mut rt);
        rt.click("menu-earlier-place");
        step(&mut rt);
        assert_eq!(page.take("play"), [json!("earlier:aa")]);
        // A game the page can't start shows why instead of Start.
        rt.click("slot2");
        step(&mut rt);
        assert!(!shown(&rt, "menu-start"));
        rt.click("menu-menu");
        step(&mut rt);
        // A file added through the page shows on the next poll.
        page.answer("poll", json!({"changed": true}));
        page.answer(
            "tiles",
            json!([{"key": "cc", "name": "Added", "detail": "GameCube · GZLE01"}]),
        );
        rt.frame(0.2);
        page.answer("poll", json!({}));
        assert_eq!(rt.state.menu.tiles().len(), 1);
        // Add a game stays in the first slot.
        page.take("pick");
        rt.click("slot0");
        step(&mut rt);
        assert_eq!(page.take("pick").len(), 1);
    }

    #[test]
    fn web_settings_come_from_the_page_and_go_back_to_it() {
        let page = Rc::new(Recorder::default());
        page.answer(
            "settings",
            json!({
                "display": {"display_filter": "nearest", "scale": 2, "pacing": "spin"},
                "capabilities": {"maxTextureSize": 8192, "samples": [1, 4]},
                "sound": {"volume": 0.5, "mute": false},
                "overlay": {"shown": true},
            }),
        );
        let mut menu = WebMenu::new(page.clone());
        let data = menu.settings().unwrap();
        assert_eq!(data.display.global["pacing"], "spin");
        assert_eq!(data.sound.volume, 0.5);
        assert!(data.overlay.shown);
        assert!(!data.offered.dsu && !data.offered.disc && data.offered.pacing);
        let mut rt = home(&page);
        rt.click("options");
        step(&mut rt);
        assert!(shown(&rt, "settings-display") && !shown(&rt, "settings-disc"));
        rt.click("settings-display");
        step(&mut rt);
        let settings = rt.state.settings.as_mut().unwrap();
        let rows = settings.rows();
        let keys: Vec<_> = rows.iter().map(|row| row.key).collect();
        assert!(keys.contains(&"display_filter") && keys.contains(&"pacing"));
        assert!(!keys.contains(&"vsync"));
        settings.cycle("display_filter", true);
        settings.cycle("pacing", true);
        settings.save(rt.state.menu.as_mut());
        let saved = page.take("saveDisplay");
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0]["pacing"], "sleep");
        assert!(saved[0]["display_filter"].is_string());
        // Sound saves through the page too, rounded as the desktop file stores it.
        let settings = rt.state.settings.as_mut().unwrap();
        settings.page = crate::settings::Page::Sound;
        settings.step_volume(true);
        settings.save(rt.state.menu.as_mut());
        assert_eq!(
            page.take("saveSound"),
            [json!({"volume": 0.55, "mute": false})]
        );
    }

    fn game(page: &Rc<Recorder>) -> Runtime<WebGame> {
        let mut rt = game_app(page.clone()).headless_runtime((640.0, 480.0), Env::new(false, 2.0));
        rt.frame(0.0);
        rt
    }

    /// The browser's own pages through the real page adapter, wire format and all (see
    /// `screens.rs`).
    pub(crate) fn tour(visit: &mut impl crate::screens::Visit) {
        let page = Rc::new(Recorder::default());
        let mut state = json!({
            "console":"wii","pads":[{"slot":0,"id":"USB Gamepad","standard":false,"learned":true},{"slot":1,"id":"Arcade controller","standard":false,"learned":false}],
            "remotes":{"extensions":["nunchuk","none","none","none"],"swingStrength":1.2},
            "phone":{"available":true,"url":"https://alchemii.example/phone#demo","peers":[{"slot":0,"name":"Phone","via":"direct"},{"slot":1,"name":"Tablet","via":"relay"}]},
            "storage":{"enabled":true,"persistent":true},
            "downloads":{"report":true,"capture":true,"recording":true},
            "calibrationItems":[["Manual","calibrate-pointer"],["Automatic","auto-calibrate-pointer"],["Clear","clear-automatic-calibration"],["Reset","reset-pointer-calibration"]]
        });
        page.answer("state", state.clone());
        let mut rt = game_app(page.clone()).headless_runtime((1280., 800.), Env::new(false, 1.));
        rt.frame(0.);
        rt.state.home_pressed();
        step(&mut rt);
        rt.click("home-page-controller");
        visit.see(&mut rt, "web-controller");
        for (key, name) in [
            ("home-Phones", "web-phone"),
            ("home-Motion", "web-motion"),
            ("home-Pads", "web-gamepads"),
        ] {
            rt.click(key);
            visit.see(&mut rt, name);
            if key == "home-Pads" {
                state["learning"] = json!({"prompt":"Press A","done":false});
                page.answer("state", state.clone());
                rt.state.refresh();
                visit.see(&mut rt, "web-learning");
                state["learning"] = Value::Null;
                page.answer("state", state.clone());
                rt.state.refresh();
            }
            rt.click("panel-Back");
            step(&mut rt);
        }
        rt.click("home-back");
        step(&mut rt);
        rt.click("home-page-settings");
        visit.see(&mut rt, "web-settings");
        for (key, name) in [
            ("tool-Storage", "web-storage"),
            ("tool-Downloads", "web-captures"),
        ] {
            rt.click(key);
            visit.see(&mut rt, name);
            if key == "tool-Storage" {
                rt.click("panel-Import");
                visit.see(&mut rt, "web-import");
                rt.click("panel-Back");
                step(&mut rt);
            }
            rt.click("panel-Back");
            step(&mut rt);
        }
        rt.state.home_pressed();
        for (stage, prompt) in [
            ("first", "Move the cursor tip to the target, then click."),
            (
                "preview",
                "Try moving the pointer. Save the mapping if it feels right.",
            ),
        ] {
            state["calibration"] = json!({"stage":stage,"prompt":prompt,"target":[0.25,0.25],"automatic":stage=="preview"});
            page.answer("state", state.clone());
            rt.state.refresh();
            step(&mut rt);
            visit.see(&mut rt, &format!("web-calibration-{stage}"));
        }
        page.answer("state",json!({"phone":{"available":false},"pads":[],"storage":{"enabled":true,"persistent":true}}));
        page.answer("settings", json!({"dsu":{}}));
        page.answer("controls", json!({}));
        let mut menu = home(&page);
        menu.click("options");
        visit.see(&mut menu, "web-options");
        menu.click("settings-menu");
        step(&mut menu);
        menu.click("folders");
        visit.see(&mut menu, "web-save-data");
        menu.click("save-back");
        step(&mut menu);
        menu.click("options");
        step(&mut menu);
        menu.click("settings-controls");
        visit.see(&mut menu, "web-controls");
        menu.click("tool-Phones");
        visit.see(&mut menu, "web-pair-help");
    }

    #[test]
    fn one_press_starts_the_automatic_calibration_and_its_note_offers_undo() {
        let page = Rc::new(Recorder::default());
        let state = |stage: &str| {
            json!({
                "calibrationItems": [["Calibrate pointer", "calibrate-pointer"],
                    ["Auto-calibrate pointer", "auto-calibrate-pointer"]],
                "calibration": {"stage": stage, "automatic": true},
            })
        };
        page.answer("state", state("closed"));
        let mut rt = game(&page);
        rt.state.home_pressed();
        step(&mut rt);
        rt.click("home-page-controller");
        rt.frame(1.0 / 60.0);
        rt.click("home-auto-calibrate");
        rt.frame(1.0 / 60.0);
        assert_eq!(page.take("calibrate")[0]["action"], "auto");
        assert!(rt.state.home.is_none(), "HOME closes at once");
        page.answer("state", state("saved"));
        rt.state.refresh();
        step(&mut rt);
        assert!(shown(&rt, "calibration-close"));
        rt.click("calibration-undo");
        assert_eq!(page.take("calibrate")[0]["action"], "undo");
    }

    #[test]
    fn home_over_a_title_opens_the_controllers_pages_and_saves_through_the_page() {
        let page = Rc::new(Recorder::default());
        page.answer("controls", json!({}));
        page.answer(
            "sources",
            json!({ "gamepads": [{ "name": "Pad" }], "keyboard": true }),
        );
        let mut rt = game(&page);
        rt.state.home_pressed();
        step(&mut rt);
        for key in ["home-page-controller", "home-controllers", "port-remote-1"] {
            assert!(shown(&rt, key), "{key} is shown");
            rt.click(key);
            rt.frame(1.0 / 60.0);
        }
        // Auto, then Nobody.
        rt.click("port-source-1");
        rt.frame(1.0 / 60.0);
        rt.click("settings-save");
        rt.frame(1.0 / 60.0);
        let saved = page.take("saveControls");
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0]["controller_ports"]["remote"][0], "off");
        // Escape goes back to HOME's controller page; the title stays paused.
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
        assert!(shown(&rt, "home-controllers"));
        assert_eq!(commands(&page), ["pause"]);
    }

    #[test]
    fn home_over_a_title_saves_display_sound_and_overlay_through_the_page() {
        let page = Rc::new(Recorder::default());
        page.answer(
            "settings",
            json!({
                "display": {}, "sound": { "volume": 0.5, "mute": false },
                "capabilities": { "samples": [1,4] },
                "identity": { "disc_id": "TEST01", "disc_number": 0, "revision": 0 }
            }),
        );
        page.answer("pictureSize", json!([608, 456]));
        let mut rt = game(&page);
        rt.state.home_pressed();
        step(&mut rt);
        for (entry, change) in [
            ("settings-display", "setting-display_fit-next"),
            ("settings-sound", "setting-volume-next"),
            ("settings-overlay", "setting-overlay_shown-next"),
        ] {
            for key in [
                "home-page-settings",
                entry,
                change,
                "settings-save",
                "settings-back",
                "settings-menu",
            ] {
                assert!(shown(&rt, key), "{key}");
                rt.click(key);
                step(&mut rt);
            }
        }
        assert_eq!(
            page.take("saveDisplay"),
            [json!({
                "allGames": false, "edits": { "display_fit": "whole" }, "inherit": []
            })]
        );
        assert_eq!(
            page.take("saveSound"),
            [json!({ "volume": 0.55, "mute": false })]
        );
        assert_eq!(page.take("saveOverlay")[0]["shown"], true);
        assert_eq!(commands(&page), ["pause"]);
    }

    fn commands(page: &Recorder) -> Vec<String> {
        page.take("command")
            .into_iter()
            .map(|arg| match arg["slot"].as_u64() {
                Some(0) | None => arg["name"].as_str().unwrap().to_owned(),
                Some(slot) => format!("{} {slot}", arg["name"].as_str().unwrap()),
            })
            .collect()
    }

    #[test]
    fn home_opens_over_the_game_pauses_and_closing_resumes() {
        let page = Rc::new(Recorder::default());
        let mut rt = game(&page);
        assert!(!shown(&rt, "home-overlay"));
        rt.state.home_pressed();
        step(&mut rt);
        assert!(shown(&rt, "home-overlay"));
        assert_eq!(commands(&page), ["pause"]);
        rt.click("home-close");
        for _ in 0..60 {
            step(&mut rt);
        }
        assert!(!shown(&rt, "home-overlay"));
        assert_eq!(commands(&page), ["resume"]);
        // Escape on the overlay canvas closes it too, and nothing is sent once it settles.
        rt.state.home_pressed();
        step(&mut rt);
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        for _ in 0..60 {
            step(&mut rt);
        }
        assert_eq!(commands(&page), ["pause", "resume"]);
    }

    #[test]
    fn page_navigation_reaches_reset_and_menu_and_slots_say_not_available() {
        let page = Rc::new(Recorder::default());
        let mut rt = game(&page);
        rt.state.home_pressed();
        // The second Right goes from No to Yes in the question.
        for step_to in [
            Navigate::Right,
            Navigate::Right,
            Navigate::Select,
            Navigate::Right,
            Navigate::Select,
        ] {
            rt.state.navigate(step_to, &mut Tx::default());
            step(&mut rt);
        }
        assert_eq!(commands(&page), ["pause", "reset", "resume"]);
        rt.state.home_pressed();
        step(&mut rt);
        rt.click("home-menu");
        step(&mut rt);
        rt.click("home-confirm");
        step(&mut rt);
        assert_eq!(commands(&page), ["pause", "menu", "resume"]);
        rt.state.home_pressed();
        step(&mut rt);
        rt.click("home-page-save");
        step(&mut rt);
        assert!(rt.find("home-save-1").is_some());
        assert!(
            rt.state
                .home
                .as_ref()
                .is_some_and(|home| home.page == home_screen::Page::Save)
        );
    }

    #[test]
    fn the_overlay_shows_the_pages_figures_and_its_shortcut_saves_through_the_page() {
        let page = Rc::new(Recorder::default());
        page.answer("overlay", json!({"shown": false}));
        let mut rt = game(&page);
        assert!(!rt.state.shortcut("f2"));
        assert!(rt.state.shortcut("f3"));
        step(&mut rt);
        assert!(shown(&rt, "overlay"));
        assert_eq!(page.take("saveOverlay")[0]["shown"], true);
        rt.state
            .stats(&json!({"fields": 600, "elapsed": 10.0, "speed": 1.0}));
        rt.state
            .stats(&json!({"fields": 630, "elapsed": 10.5, "speed": 0.995, "fieldMs": 4.5}));
        step(&mut rt);
        let lines = rt.state.meter.lines(&rt.state.overlay.stats);
        assert!(lines.contains(&"VPS 60.0".to_owned()), "{lines:?}");
        assert!(lines.contains(&"Speed 100 %".to_owned()), "{lines:?}");
        // Under the HOME screen the shortcut does nothing.
        rt.state.home_pressed();
        assert!(!rt.state.shortcut("f3"));
    }
}
