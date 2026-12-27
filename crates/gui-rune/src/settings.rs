//! The settings menu (docs/rune-gui-rust.md, slice 5): Wii-style pages reached from the home
//! menu's Options button. A page lists only what the platform and back end offer: the display
//! rows come from `alchemii_gui::display::rows` over the capability query, so an option the
//! GPU, the surface or the renderer can't honour is not shown. Edits are kept until Save, and
//! go to the same settings files the CLI and the games read ([`Menu`]).

use crate::art::Picture;
use crate::controllers::{self, DsuData, Field};
use crate::cue::{self, Cue};
use crate::focus::Focused;
use crate::frame::Player;
use crate::home_screen::Quick;
use crate::host::dsu::{self, DsuServerConfig, DsuServerStatus};
use crate::menu::Menu;
use crate::overlay::{self, Corner, Overlay, Size, Stat};
use crate::panels::Kind;
use crate::phone::{self, Phone};
use crate::ports::{self as port_view, Sources};
#[cfg(test)]
use crate::theme;
use alchemii_gui::controls::{self as binds, Controls};
use alchemii_gui::display::{self, Capabilities, Edits, Preferences, Row};
use alchemii_gui::ports::{Kind as PortKind, Port, Source};
use rune::El;
use serde_json::{Value, json};

pub(crate) mod view;
pub(crate) use view::view;

/// Everything the settings pages read, from the platform side ([`Menu::settings`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Data {
    /// The global display preferences (the settings file, the configuration file, flags).
    pub display: Preferences,
    pub capabilities: Capabilities,
    /// Texture pack folders found.
    pub packs: Vec<String>,
    pub sound: Sound,
    /// The in-game overlay (the settings file's `overlay`).
    pub overlay: Overlay,
    pub dsu: DsuData,
    pub disc: Disc,
    /// The pages the platform can offer; the list hides the rest.
    pub offered: Offered,
}

/// Which settings pages a platform offers. The desktop offers every page but Performance
/// pacing; the browser has no disc cache and no DSU socket on its home page, and adds
/// Performance pacing (spec 04c, `pacing`) to its Display page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offered {
    pub display: bool,
    pub sound: bool,
    pub overlay: bool,
    pub dsu: bool,
    pub disc: bool,
    /// "Connect a phone": the browser reaches phones its own way.
    pub phone: bool,
    /// The browser-only `pacing` row (`sleep` or `spin`) on the Display page.
    pub pacing: bool,
}

impl Offered {
    /// The desktop's pages.
    pub const DESKTOP: Offered = Offered {
        display: true,
        sound: true,
        overlay: true,
        dsu: true,
        disc: true,
        phone: true,
        pacing: false,
    };
}

impl Default for Offered {
    fn default() -> Self {
        Offered::DESKTOP
    }
}

/// The Performance pacing row (spec 04c): the machine worker polls instead of sleeping.
fn pacing_row(preferences: &Preferences, edits: &Edits) -> Row {
    let global = preferences.global.get("pacing");
    let saved = preferences.disc.get("pacing").or(global).cloned();
    let selected = match edits.get("pacing") {
        Some(edit) => edit.clone().or_else(|| global.cloned()),
        None => saved,
    }
    .filter(|value| value == "spin")
    .unwrap_or_else(|| json!("sleep"));
    Row {
        key: "pacing",
        label: "Performance pacing",
        selected_label: if selected == "spin" { "On" } else { "Off" }.to_owned(),
        selected,
        choices: vec![(json!("sleep"), "Off".into()), (json!("spin"), "On".into())],
        note: Some("Keeps one CPU core busy so heavy scenes run on fast cores.".into()),
        locked: false,
        pending: edits.contains_key("pacing"),
        restart: "",
    }
}

/// How games read their disc (the configuration file's `disc_in_ram` and `disc_cache_mib`),
/// shown as one "Memory for game data" choice: Auto (neither), a size, or Whole disc.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Disc {
    /// Whole disc: read the whole disc into memory in the background when it fits.
    pub in_ram: bool,
    /// Memory for decoded disc blocks in MiB; `None` is Auto (sized from free memory), 0
    /// turns it off.
    pub cache_mib: Option<u32>,
    /// The configuration file's `auto_resume` turned off: a game started from its tile does
    /// not carry on from where it was left (spec 06e section 5).
    pub resume_off: bool,
}

/// The fixed sizes on offer, in MiB, between Auto and Whole disc.
const CACHE_SIZES: [u32; 5] = [0, 256, 512, 1024, 2048];

impl Disc {
    /// The "Memory for game data" choice: `"auto"`, `"whole"` or a size in MiB.
    fn memory(&self) -> Value {
        match (self.in_ram, self.cache_mib) {
            (true, _) => json!("whole"),
            (false, None) => json!("auto"),
            (false, Some(mib)) => json!(mib),
        }
    }

    fn set_memory(&mut self, value: &Value) {
        let size = value.as_u64().and_then(|n| u32::try_from(n).ok());
        self.in_ram = value == "whole";
        self.cache_mib = if self.in_ram { None } else { size };
    }
}

/// Master volume and mute (the configuration file's `volume` and `mute`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sound {
    /// 0–1.
    pub volume: f32,
    pub mute: bool,
}

impl Default for Sound {
    fn default() -> Self {
        Sound {
            volume: 1.0,
            mute: false,
        }
    }
}

impl Sound {
    pub fn read(config: &Value) -> Self {
        Self {
            volume: config["volume"].as_f64().map_or(1., |v| v as f32),
            mute: config["mute"].as_bool().unwrap_or(false),
        }
    }

    pub fn write(self, config: &mut serde_json::Map<String, Value>, locked: [bool; 2]) {
        if !locked[0] {
            config.insert(
                "volume".into(),
                json!((f64::from(self.volume) * 100.).round() / 100.),
            );
        }
        if !locked[1] {
            if self.mute {
                config.insert("mute".into(), json!(true));
            } else {
                config.remove("mute");
            }
        }
    }
}

impl Disc {
    pub fn read(config: &Value) -> Self {
        Self {
            in_ram: config["disc_in_ram"].as_bool().unwrap_or(false),
            cache_mib: config["disc_cache_mib"]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok()),
            resume_off: config["auto_resume"].as_bool() == Some(false),
        }
    }

    pub fn write(self, config: &mut serde_json::Map<String, Value>, memory_locked: bool) {
        for (key, value) in [
            ("disc_in_ram", self.in_ram.then_some(json!(true))),
            ("disc_cache_mib", self.cache_mib.map(|v| json!(v))),
            ("auto_resume", self.resume_off.then_some(json!(false))),
        ] {
            if memory_locked && key != "auto_resume" {
                continue;
            }
            if let Some(value) = value {
                config.insert(key.into(), value);
            } else {
                config.remove(key);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RunningSettings {
    pub picture: Option<[usize; 2]>,
    /// The last picture as it was drawn, and its place in the window.
    pub shown: Option<display::Shown>,
    pub sound_locked: [bool; 2],
    pub disc_memory_locked: bool,
    pub vsync_restart: bool,
    pub is_wii: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    List,
    Display,
    Sound,
    /// The shell's own music and effects ([`crate::sounds`]).
    Sounds,
    Overlay,
    /// The DSU servers.
    Controllers,
    /// One server's address and slots.
    Server(usize),
    /// One slot of a server.
    Slot(usize, usize),
    /// How discs are read: the block cache, the whole disc in memory.
    Disc,
    /// The Controllers screen (spec 06d §5): a card per Wii Remote and GameCube port, and
    /// the way to buttons, keys, Remote options and the DSU servers.
    Controls,
    /// Real Remotes, pointer calibration, motion and swing.
    Remotes,
    /// Keyboard bindings.
    Keys,
    /// Gamepad bindings.
    Pad,
    /// What plays one port: its source picker and extension (spec 06d §5).
    Port(Port),
    /// Connect a phone (`phone.rs`).
    Phone,
}

impl Page {
    pub(crate) fn dsu(self) -> bool {
        matches!(self, Page::Controllers | Page::Server(_) | Page::Slot(..))
    }

    /// A page of the configuration file's controller settings ([`Controls`]).
    pub(crate) fn controls(self) -> bool {
        matches!(self, Page::Remotes | Page::Keys | Page::Pad)
    }

    /// Any page of the Controllers screen, whose edits are kept until Save or leaving it.
    pub(crate) fn controller(self) -> bool {
        self.controls() || self.live()
    }

    /// A page showing live controller and DSU status, refreshed while it shows.
    pub(crate) fn live(self) -> bool {
        self.dsu() || matches!(self, Page::Controls | Page::Port(_) | Page::Phone)
    }
}

/// The settings menu's state while it is open.
pub(crate) struct Settings {
    running: Option<RunningSettings>,
    all_games: bool,
    pub page: Page,
    /// Loaded when the menu opens; `None` if loading failed (the error says why).
    pub data: Option<Data>,
    /// Display edits not saved yet.
    pub edits: Edits,
    /// The sound settings as edited.
    pub sound: Sound,
    /// The overlay settings as edited.
    pub overlay: Overlay,
    /// The DSU servers as edited.
    pub dsu: Vec<DsuServerConfig>,
    /// The disc settings as edited.
    pub disc: Disc,
    /// The server field being typed into.
    pub typing: Option<(usize, Field)>,
    /// The servers' live status, refreshed while a DSU page shows.
    pub status: Vec<DsuServerStatus>,
    pub status_at: Option<rune::time::Instant>,
    /// Which page of rows shows.
    pub rows_page: usize,
    /// How far the Menu sounds list is scrolled, in points.
    pub scrolled: f32,
    pub error: Option<String>,
    /// The saved controller settings, or why the platform has none.
    pub saved_controls: Result<Controls, String>,
    /// The controller settings as edited.
    pub controls: Controls,
    /// The sources connected now, for the port cards and pickers (spec 06d).
    pub sources: Sources,
    /// The phone page.
    pub phone: Phone,
    /// Pending change to the shared motion preference.
    reduce_motion: bool,
    /// The keyboard destination waiting for a key press.
    pub capturing: Option<&'static str>,
}

/// The settings file's side of the pages: the home menu's platform ([`Menu`]) or, for the
/// controller pages HOME shows, the running game.
pub(crate) trait Store {
    fn settings(&mut self) -> Result<Data, String>;
    fn save_display(&mut self, edits: &Edits) -> Result<(), String>;
    fn save_display_for(&mut self, edits: &Edits, _all_games: bool) -> Result<(), String> {
        self.save_display(edits)
    }
    fn running_settings(&self) -> Option<RunningSettings> {
        None
    }
    fn save_sound(&mut self, sound: Sound) -> Result<(), String>;
    fn save_overlay(&mut self, overlay: &Overlay) -> Result<(), String>;
    fn save_disc(&mut self, disc: Disc) -> Result<(), String>;
    fn save_dsu(&mut self, servers: &[DsuServerConfig]) -> Result<(), String>;
    fn controls(&mut self) -> Result<Controls, String>;
    fn save_controls(&mut self, controls: &Controls) -> Result<(), String>;
    fn sources(&mut self) -> Sources;
    fn dsu_status(&mut self) -> Vec<DsuServerStatus>;
    /// The DSU servers as they are now, where reconnecting can have changed them.
    fn dsu_servers(&mut self) -> Option<Vec<DsuServerConfig>>;
    fn phone_plan(&mut self, servers: &[DsuServerConfig]) -> dsu::scan::Plan;
    fn level_phone(&mut self, server: usize, slot: usize) -> Result<String, String>;
    /// How `player` (1–4) holds their phone in the running game, if they chose there.
    fn pose(&mut self, _player: u8) -> Option<dsu::DsuPose> {
        None
    }
    /// Sets it for the running game; false in the home menu, where the phone's own row
    /// holds it for every game.
    fn set_pose(&mut self, _player: u8, _: dsu::DsuPose) -> bool {
        false
    }
}

impl<M: Menu + ?Sized> Store for M {
    fn running_settings(&self) -> Option<RunningSettings> {
        Menu::running_settings(self)
    }
    fn settings(&mut self) -> Result<Data, String> {
        Menu::settings(self)
    }
    fn save_display(&mut self, edits: &Edits) -> Result<(), String> {
        Menu::save_display(self, edits)
    }
    fn save_display_for(&mut self, edits: &Edits, all_games: bool) -> Result<(), String> {
        Menu::save_display_for(self, edits, all_games)
    }
    fn save_sound(&mut self, sound: Sound) -> Result<(), String> {
        Menu::save_sound(self, sound)
    }
    fn save_overlay(&mut self, overlay: &Overlay) -> Result<(), String> {
        Menu::save_overlay(self, overlay)
    }
    fn save_disc(&mut self, disc: Disc) -> Result<(), String> {
        Menu::save_disc(self, disc)
    }
    fn save_dsu(&mut self, servers: &[DsuServerConfig]) -> Result<(), String> {
        Menu::save_dsu(self, servers)
    }
    fn controls(&mut self) -> Result<Controls, String> {
        Menu::controls(self)
    }
    fn save_controls(&mut self, controls: &Controls) -> Result<(), String> {
        Menu::save_controls(self, controls)
    }
    fn sources(&mut self) -> Sources {
        Menu::sources(self)
    }
    fn dsu_status(&mut self) -> Vec<DsuServerStatus> {
        Menu::dsu_status(self)
    }
    fn dsu_servers(&mut self) -> Option<Vec<DsuServerConfig>> {
        Menu::dsu_servers(self)
    }
    fn phone_plan(&mut self, servers: &[DsuServerConfig]) -> dsu::scan::Plan {
        Menu::phone_plan(self, servers)
    }
    fn level_phone(&mut self, server: usize, slot: usize) -> Result<String, String> {
        Menu::level_phone(self, server, slot)
    }
}

/// The window the settings pages draw in: the home menu, or the game window under HOME.
pub(crate) trait Host: Focused {
    fn settings(&self) -> Option<&Settings>;
    fn settings_mut(&mut self) -> Option<&mut Settings>;
    /// Saves the open page's changes (Save).
    fn save_settings(&mut self);
    /// The platform offers the tool page `kind`.
    fn offers(&self, kind: Kind) -> bool;
    fn open_panel(&mut self, kind: Kind);
    fn games_folders(&self) -> bool {
        false
    }
    fn open_games_folders(&mut self) {}
    fn note(&mut self, text: String);
    fn close_settings(&mut self);
    /// Close in the top bar: out of the settings, and of HOME.
    fn leave(&mut self);
    fn pic(&self, picture: Picture) -> El;
    /// What the bar says under a page's title: the running game.
    fn subtitle(&self) -> &str;
    /// A line from the session (a slot command's answer, say).
    fn status(&self) -> &str {
        ""
    }
    /// The connected players for the bottom bar, where the platform has controller settings.
    fn players(&self) -> Option<Vec<Player>> {
        self.settings().and_then(Settings::shown_players)
    }
    /// Leaves the open page (Back).
    fn settings_back(&mut self) {
        if let Some(settings) = self.settings_mut() {
            settings.back();
        }
    }
    /// When saved controller changes take effect, for the Controllers screen's note.
    fn applies(&self) -> &'static str {
        "Changes apply when a game next starts."
    }
}

/// Display rows per page.
pub(crate) const ROWS_PER_PAGE: usize = 6;
const INHERIT_DISPLAY: &str = "@inherit-display";
const VOLUME_STEP: f32 = 0.05;
const SHARPNESS_STEP: f64 = 0.05;

impl Settings {
    pub fn open<M: Store + ?Sized>(menu: &mut M) -> Self {
        let (data, error) = match menu.settings() {
            Ok(data) => (Some(data), None),
            Err(error) => (None, Some(error)),
        };
        let saved_controls = menu.controls();
        Settings {
            running: menu.running_settings(),
            all_games: false,
            controls: saved_controls.clone().unwrap_or_default(),
            sources: if saved_controls.is_ok() {
                menu.sources()
            } else {
                Sources::default()
            },
            saved_controls,
            phone: Phone::default(),
            reduce_motion: crate::theme::reduced(),
            capturing: None,
            page: Page::List,
            sound: data.as_ref().map(|data| data.sound).unwrap_or_default(),
            overlay: data
                .as_ref()
                .map(|data| data.overlay.clone())
                .unwrap_or_default(),
            dsu: data
                .as_ref()
                .map(|data| data.dsu.servers.clone())
                .unwrap_or_default(),
            disc: data.as_ref().map(|data| data.disc).unwrap_or_default(),
            typing: None,
            status: Vec::new(),
            status_at: None,
            data,
            edits: Edits::new(),
            rows_page: 0,
            scrolled: 0.,
            error,
        }
    }

    fn display_preferences<'a>(&self, data: &'a Data) -> std::borrow::Cow<'a, Preferences> {
        if self.all_games && data.display.per_disc {
            let mut global = data.display.clone();
            global.per_disc = false;
            global.disc.clear();
            std::borrow::Cow::Owned(global)
        } else {
            std::borrow::Cow::Borrowed(&data.display)
        }
    }

    /// Whether the overlay's page is open, with its preview.
    pub(crate) fn edits_overlay(&self) -> bool {
        self.page == Page::Overlay
    }

    /// The open page's rows: display settings, or the overlay's.
    pub fn rows(&self) -> Vec<Row> {
        if self.page.controls() {
            let Ok(saved) = &self.saved_controls else {
                return Vec::new();
            };
            return controls_rows(self.page, saved, &self.controls, self.capturing);
        }
        match (&self.data, self.page) {
            (Some(data), Page::Overlay) => overlay_rows(&data.overlay, &self.overlay),
            (Some(data), Page::Slot(server, slot)) => match self.dsu.get(server) {
                Some(edited) => controllers::slot_rows(
                    data.dsu.servers.get(server).map(|saved| &saved.slots[slot]),
                    &edited.slots[slot],
                    data.dsu.overridden,
                ),
                None => Vec::new(),
            },
            (Some(data), Page::Disc) => {
                let mut rows = disc_rows(&data.disc, &self.disc);
                if let Some(running) = self.running {
                    rows[0].locked = running.disc_memory_locked;
                    rows[0].restart = "After a restart";
                    rows[1].restart = "Next launch";
                }
                rows
            }
            (
                Some(_),
                Page::Controllers
                | Page::Server(_)
                | Page::Controls
                | Page::Port(_)
                | Page::Phone
                | Page::Sounds,
            ) => Vec::new(),
            (Some(data), _) => {
                let preferences = self.display_preferences(data);
                let mut rows =
                    display::rows(&preferences, &self.edits, &data.capabilities, &data.packs);
                if data.offered.pacing {
                    rows.retain(|row| !matches!(row.key, "texture_pack" | "texture_dump"));
                    rows.push(pacing_row(&preferences, &self.edits));
                }
                if self.page == Page::Display
                    && let Some(running) = self.running
                {
                    let shown = running.shown.map(|shown| {
                        // The game follows a pending resolution once it is saved.
                        let scale = |preferences: &Preferences| {
                            let resolved = preferences.resolve(&data.capabilities);
                            resolved["scale"].effective.as_u64().unwrap_or(1) as u32
                        };
                        let old = scale(&data.display);
                        let new = if self.all_games && data.display.disc.contains_key("scale") {
                            old
                        } else {
                            scale(&preferences.edited(&self.edits))
                        };
                        display::Shown {
                            picture: shown.picture.map(|size| size * new / old),
                            ..shown
                        }
                    });
                    for row in &mut rows {
                        if row.key == "display_filter" && row.selected == "spatial" {
                            row.note = display::spatial(data.capabilities.upscaler, shown)
                                .1
                                .map(str::to_owned);
                        }
                        if row.key == "vsync" && running.vsync_restart {
                            row.restart = "The window sets synchronization when it opens.";
                        }
                        if row.key == "scale"
                            && let Some([width, height]) = running.picture
                        {
                            let label = |value: &Value| {
                                let scale = value.as_u64().unwrap_or(1) as usize;
                                let name = if scale == 1 {
                                    "Original".into()
                                } else {
                                    format!("{scale}×")
                                };
                                format!("{name} ({}×{})", width * scale, height * scale)
                            };
                            row.selected_label = label(&row.selected);
                            for (value, name) in &mut row.choices {
                                *name = label(value);
                            }
                        }
                        if preferences.per_disc
                            && !row.locked
                            && (preferences.disc.contains_key(row.key)
                                || self.edits.contains_key(row.key))
                        {
                            row.choices
                                .push((json!(INHERIT_DISPLAY), "Use global setting".into()));
                            if self.edits.get(row.key) == Some(&None) {
                                row.selected = json!(INHERIT_DISPLAY);
                                row.selected_label = "Use global setting".into();
                            }
                        }
                    }
                    if data.display.per_disc {
                        let scope = json!(self.all_games);
                        let mut row = choice_row(
                            "display_scope",
                            "Save settings for",
                            vec![
                                (json!(false), "This game".into()),
                                (json!(true), "All games".into()),
                            ],
                            scope.clone(),
                            scope,
                        );
                        row.locked = !self.edits.is_empty();
                        if row.locked {
                            row.note =
                                Some("Save your display edits before switching scope.".into());
                        }
                        rows.insert(0, row);
                    }
                }
                if self.page == Page::Display {
                    rows.push(choice_row(
                        "reduce_motion",
                        "Reduce motion",
                        vec![(json!(false), "Off".into()), (json!(true), "On".into())],
                        json!(self.reduce_motion),
                        json!(crate::theme::reduced()),
                    ));
                }
                rows
            }
            (None, _) => Vec::new(),
        }
    }

    pub fn row_pages(&self) -> usize {
        self.rows().len().div_ceil(ROWS_PER_PAGE).max(1)
    }

    /// Turns the open page's list (the wheel, Page Up and Down, the shoulder buttons).
    pub fn turn_page(&mut self, forward: bool) -> bool {
        let pages = match self.page {
            Page::Port(port) => {
                port_view::choices(port, &self.controls, &self.sources, &self.dsu, &self.status)
                    .len()
                    .div_ceil(CHOICES_PER_PAGE)
            }
            _ => self.row_pages(),
        };
        let next = if forward {
            Some(self.rows_page + 1).filter(|&page| page < pages)
        } else {
            self.rows_page.checked_sub(1)
        };
        match next {
            Some(page) => {
                self.rows_page = page;
                cue::play(Cue::Page { forward });
            }
            None if pages > 1 => cue::play(Cue::Edge { forward }),
            None => return false,
        }
        true
    }

    /// Whether anything on the open page differs from what is saved.
    pub fn changed(&self) -> bool {
        match self.page {
            Page::Display => {
                !self.edits.is_empty() || self.reduce_motion != crate::theme::reduced()
            }
            Page::Sound => self
                .data
                .as_ref()
                .is_some_and(|data| data.sound != self.sound),
            Page::Overlay => self
                .data
                .as_ref()
                .is_some_and(|data| data.overlay != self.overlay),
            Page::Disc => self
                .data
                .as_ref()
                .is_some_and(|data| data.disc != self.disc),
            Page::Controllers
            | Page::Server(_)
            | Page::Slot(..)
            | Page::Remotes
            | Page::Keys
            | Page::Pad
            | Page::Controls
            | Page::Port(_) => self.controls_changed() || self.dsu_changed(),
            // The phone page saves by itself.
            Page::List | Page::Sounds | Page::Phone => false,
        }
    }

    /// The controller settings differ from what is saved.
    fn controls_changed(&self) -> bool {
        self.saved_controls
            .as_ref()
            .is_ok_and(|saved| *saved != self.controls)
    }

    /// The DSU servers differ from what is saved.
    fn dsu_changed(&self) -> bool {
        self.data
            .as_ref()
            .is_some_and(|data| data.dsu.servers != self.dsu)
    }

    /// Why the pending display edits can't be saved, if they can't.
    pub fn edit_error(&self) -> Option<String> {
        if self.page.controller() {
            if !self.dsu_changed() {
                return None;
            }
            if self.data.as_ref().is_some_and(|data| data.dsu.overridden) {
                return Some(
                    "The configuration file sets the DSU servers; change them there.".into(),
                );
            }
            return controllers::error(&self.dsu);
        }
        let data = self.data.as_ref()?;
        display::edit_error(
            &self.display_preferences(data),
            &self.edits,
            &data.capabilities,
        )
    }

    /// Records `value` for `key`, dropping the edit when it matches the saved value.
    fn change(&mut self, key: &str, value: Value) {
        if self.page.controls() {
            set_control(&mut self.controls, key, value);
            return;
        }
        let Some(data) = &self.data else { return };
        if self.page == Page::Overlay {
            set_overlay(&mut self.overlay, key, value);
            return;
        }
        if self.page == Page::Disc {
            match key {
                "game_memory" => self.disc.set_memory(&value),
                "auto_resume" => self.disc.resume_off = !value.as_bool().unwrap_or(true),
                _ => {}
            }
            return;
        }
        if let Page::Slot(server, slot) = self.page {
            if let Some(server) = self.dsu.get_mut(server) {
                controllers::set_slot(&mut server.slots[slot], key, value);
            }
            return;
        }
        if key == "display_scope" {
            self.all_games = value.as_bool().unwrap_or(false);
            return;
        }
        let preferences = self.display_preferences(data);
        let saved = if preferences.per_disc {
            &preferences.disc
        } else {
            &preferences.global
        };
        if value == INHERIT_DISPLAY {
            if saved.contains_key(key) {
                self.edits.insert(key.to_owned(), None);
            } else {
                self.edits.remove(key);
            }
        } else if saved.get(key) == Some(&value) {
            self.edits.remove(key);
        } else {
            self.edits.insert(key.to_owned(), Some(value));
        }
        // Rows can come and go (sharpness with Spatial): stay on a page that exists.
        self.rows_page = self.rows_page.min(self.row_pages() - 1);
    }

    /// Moves `key` to its next (or previous) choice on offer.
    pub fn cycle(&mut self, key: &str, forward: bool) {
        let Some(row) = self.rows().into_iter().find(|row| row.key == key) else {
            return;
        };
        if row.locked {
            return;
        }
        if self.page == Page::Keys {
            // A key row takes the next key pressed.
            self.capturing = Some(row.key);
            return;
        }
        if key == "reduce_motion" {
            self.reduce_motion = !self.reduce_motion;
            cue::play(Cue::Toggle {
                on: self.reduce_motion,
            });
            return;
        }
        if key == "sharpness" {
            let step = if forward {
                SHARPNESS_STEP
            } else {
                -SHARPNESS_STEP
            };
            let now = row.selected.as_f64().unwrap_or(0.5);
            let next = ((now + step) * 100.).round() / 100.;
            self.change(key, json!(next.clamp(0.0, 1.0)));
            cue::play(Cue::Step { up: forward });
            return;
        }
        let n = row.choices.len();
        if n == 0 {
            return;
        }
        // A saved value the platform no longer offers starts from the first choice.
        let at = row
            .choices
            .iter()
            .position(|(value, _)| *value == row.selected);
        let next = match (at, forward) {
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, _) => 0,
        };
        self.change(key, row.choices[next].0.clone());
        cue::play(if n == 2 {
            Cue::Toggle { on: next == 1 }
        } else {
            Cue::Step { up: forward }
        });
    }

    /// Steps one of HOME's quick controls and saves it at once, for this game where the
    /// platform keeps settings per game. `error` says when that failed.
    pub fn quick_step<M: Store + ?Sized>(&mut self, quick: Quick, forward: bool, store: &mut M) {
        match quick {
            Quick::Volume => {
                self.page = Page::Sound;
                self.sound.mute &= self.running.is_some_and(|run| run.sound_locked[1]);
                self.step_volume(forward);
            }
            Quick::Display(key) => {
                self.page = Page::Display;
                self.cycle(key, forward);
                // Going back to the setting for all games belongs to the Display page.
                if self.edits.get(key) == Some(&None) {
                    self.cycle(key, forward);
                }
            }
        }
        if self.changed() {
            self.save(store);
        }
        self.page = Page::Display;
    }

    /// The display setting `key` as HOME's quick controls show it.
    pub fn quick_row(&self, key: &str) -> Option<Row> {
        self.rows().into_iter().find(|row| row.key == key)
    }

    /// The volume as HOME's quick controls show it, and whether something else holds it.
    pub fn quick_volume(&self) -> Option<(Sound, bool)> {
        let offered = self.data.as_ref()?.offered.sound;
        let locked = self.running.is_some_and(|run| run.sound_locked[0]);
        offered.then_some((self.sound, locked))
    }

    /// [`Settings::players`], where the platform has controller settings.
    pub(crate) fn shown_players(&self) -> Option<Vec<Player>> {
        self.saved_controls.is_ok().then(|| self.players())
    }

    /// The connected players: the port each one plays on with its card, and what else is
    /// plugged into the player's other port. A Wii game's Remote port comes before the
    /// GameCube port of the same number.
    pub(crate) fn players(&self) -> Vec<Player> {
        if self.saved_controls.is_err() {
            return Vec::new();
        }
        let wii = self.running.is_none_or(|run| run.is_wii);
        let resolved = port_view::resolve(&self.controls, &self.sources, &self.dsu, &self.status);
        let connected = |port: Port| {
            let card = port_view::card(
                port,
                &self.controls,
                &self.sources,
                &self.dsu,
                &self.status,
                &resolved,
            );
            card.connected.then_some((port, card))
        };
        (0..4)
            .filter_map(|n| {
                let pad = connected(Port::gamecube(n));
                match (wii.then(|| connected(Port::remote(n))).flatten(), pad) {
                    (Some((port, card)), pad) => {
                        let other = pad
                            .map(|(_, pad)| pad)
                            .filter(|pad| pad.source != card.source && pad.tag != "KEYS")
                            .map(|pad| pad.source);
                        Some((port, card, other))
                    }
                    (None, pad) => pad.map(|(port, card)| (port, card, None)),
                }
            })
            .collect()
    }

    pub fn step_volume(&mut self, up: bool) {
        if self.running.is_some_and(|run| run.sound_locked[0]) {
            return;
        }
        let step = if up { VOLUME_STEP } else { -VOLUME_STEP };
        self.sound.volume = ((self.sound.volume + step) * 100.).round().clamp(0., 100.) / 100.;
        cue::play(Cue::Step { up });
    }

    /// Saves the open page's changes.
    pub fn save<M: Store + ?Sized>(&mut self, menu: &mut M) {
        let result = match self.page {
            Page::Display => {
                if let Some(error) = self.edit_error() {
                    Err(error)
                } else {
                    let display = if self.edits.is_empty() {
                        Ok(())
                    } else {
                        menu.save_display_for(&self.edits, self.all_games)
                    };
                    display.and_then(|()| {
                        if self.reduce_motion != crate::theme::reduced() {
                            crate::theme::save_reduced(self.reduce_motion)
                        } else {
                            Ok(())
                        }
                    })
                }
            }
            Page::Sound => menu.save_sound(self.sound),
            Page::Overlay => menu.save_overlay(&self.overlay),
            Page::Disc => menu.save_disc(self.disc),
            Page::Controllers
            | Page::Server(_)
            | Page::Slot(..)
            | Page::Remotes
            | Page::Keys
            | Page::Pad
            | Page::Controls
            | Page::Phone
            | Page::Port(_) => {
                self.capturing = None;
                match self.edit_error() {
                    Some(error) => Err(error),
                    None => {
                        let controls = if self.controls_changed() {
                            menu.save_controls(&self.controls)
                        } else {
                            Ok(())
                        };
                        controls.and_then(|()| {
                            if self.dsu_changed() {
                                menu.save_dsu(&self.dsu)
                            } else {
                                Ok(())
                            }
                        })
                    }
                }
            }
            Page::List | Page::Sounds => Ok(()),
        };
        match result {
            Ok(()) => {
                // Read back what was written, so the page shows the files' state.
                let status = std::mem::take(&mut self.status);
                *self = Settings {
                    page: self.page,
                    rows_page: self.rows_page,
                    all_games: self.all_games,
                    status,
                    phone: std::mem::take(&mut self.phone),
                    ..Settings::open(menu)
                };
                // A removed server's pages are gone.
                if let Page::Server(n) | Page::Slot(n, _) = self.page
                    && n >= self.dsu.len()
                {
                    self.page = Page::Controllers;
                }
                self.rows_page = self.rows_page.min(self.row_pages() - 1);
            }
            Err(error) => {
                cue::play(Cue::Error);
                self.error = Some(error);
            }
        }
    }

    /// Leaves the open page. The Controllers screen's pages go up a level keeping their
    /// edits (one Save covers them); leaving it, or any other page, drops unsaved changes.
    pub fn back(&mut self) {
        cue::play(Cue::Back);
        self.typing = None;
        if self.capturing.take().is_some() {
            return;
        }
        let up = match self.page {
            Page::Slot(server, _) => Some(Page::Server(server)),
            Page::Server(_) => Some(Page::Controllers),
            Page::Controllers | Page::Remotes | Page::Keys | Page::Pad | Page::Port(_) => {
                Some(Page::Controls)
            }
            Page::Phone if self.phone.up != Page::List => Some(self.phone.up),
            Page::Sounds if self.data.as_ref().is_some_and(|data| data.offered.sound) => {
                Some(Page::Sound)
            }
            _ => None,
        };
        if let Some(up) = up {
            self.page = up;
            self.rows_page = 0;
            return;
        }
        let up = Page::List;
        self.edits.clear();
        self.reduce_motion = crate::theme::reduced();
        if let Ok(saved) = &self.saved_controls {
            self.controls = saved.clone();
        }
        if let Some(data) = &self.data {
            self.sound = data.sound;
            self.overlay = data.overlay.clone();
            self.dsu = data.dsu.servers.clone();
            self.disc = data.disc;
        }
        self.error = None;
        self.rows_page = 0;
        self.page = up;
    }

    /// A key for the open page: the Keys row waiting for one, or the field being typed into.
    /// False when the page doesn't take it (it navigates instead).
    pub fn keyed(&mut self, key: &rune::Key) -> bool {
        if self.capture(key) {
            return true;
        }
        let Some((n, field)) = self.typing else {
            return false;
        };
        // A failed Save's message goes once the field changes again.
        self.error = None;
        let typing = if field == Field::Phone {
            if *key == rune::Key::Enter {
                self.phone.ask = Some(phone::Ask::Address);
            }
            controllers::type_address(&mut self.phone.address, key)
        } else {
            self.dsu
                .get_mut(n)
                .is_some_and(|server| controllers::type_key(server, field, key))
        };
        if !typing {
            self.typing = None;
        }
        true
    }

    /// Follows the running picture's size, which changes with the window and a saved resolution.
    pub(crate) fn refresh_running<M: Store + ?Sized>(&mut self, store: &mut M) -> bool {
        if self.page != Page::Display || self.running.is_none() {
            return false;
        }
        let running = store.running_settings().or(self.running);
        std::mem::replace(&mut self.running, running) != running
    }

    /// Refreshes the live DSU status and sources once a second while a live page shows (the
    /// phone page, with its lights, ten times); true when they changed.
    pub fn refresh<M: Store + ?Sized>(&mut self, store: &mut M) -> bool {
        let mut changed = self.refresh_phone(store);
        changed |= self.refresh_running(store);
        let every = if self.page == Page::Phone { 100 } else { 1000 };
        // Every page shows the players; only a DSU server's one needs asking for.
        if !(self.page.live()
            || self
                .dsu
                .iter()
                .any(|server| server.slots.iter().any(|slot| slot.enabled)))
            || self
                .status_at
                .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(every))
        {
            return changed;
        }
        self.status_at = Some(rune::time::Instant::now());
        // A phone that came back at another address changed the saved servers.
        if let Some(data) = &mut self.data
            && !data.dsu.overridden
            && let Some(servers) = store.dsu_servers()
            && servers != data.dsu.servers
        {
            if self.dsu == data.dsu.servers {
                self.dsu = servers.clone();
            }
            data.dsu.servers = servers;
            changed = true;
        }
        let status = store.dsu_status();
        if status != self.status {
            self.status = status;
            changed = true;
        }
        if self.saved_controls.is_ok() {
            let sources = store.sources();
            if sources != self.sources {
                self.sources = sources;
                changed = true;
            }
        }
        changed
    }

    /// Binds the key a Keys row is waiting for; false when none is waiting.
    pub fn capture(&mut self, key: &rune::Key) -> bool {
        let Some(destination) = self.capturing else {
            return false;
        };
        if *key == rune::Key::Escape {
            self.capturing = None;
        } else if let Some(name) = crate::keys::name(key) {
            self.controls.keyboard.insert(destination.to_owned(), name);
            self.capturing = None;
        }
        true
    }

    /// The hub's pages that the platform offers.
    fn hub(&self) -> Vec<(&'static str, &'static str, Page)> {
        let mut pages = Vec::new();
        if self.saved_controls.is_ok() {
            pages.extend([
                ("controls-pad", "Buttons", Page::Pad),
                ("controls-keys", "Keys", Page::Keys),
                ("controls-remotes", "Remote options", Page::Remotes),
            ]);
        }
        if self.data.as_ref().is_some_and(|data| data.offered.dsu) {
            pages.push(("settings-controllers", self.dsu_name(), Page::Controllers));
        }
        pages
    }

    /// Whether the platform has the phone page.
    fn phones(&self) -> bool {
        self.data.as_ref().is_some_and(|data| data.offered.phone)
    }

    /// The manual DSU page's name: behind the phone page it is the advanced one.
    fn dsu_name(&self) -> &'static str {
        if self.phones() {
            "Advanced"
        } else {
            "Network controllers"
        }
    }

    /// Sets `port`'s source and goes back to the cards (spec 06d §5).
    fn pick(&mut self, port: Port, source: Source) {
        port_view::pick(port, source, &mut self.controls, &mut self.dsu);
        self.page = Page::Controls;
        self.rows_page = 0;
    }
}

/// Source choices per picker page.
const CHOICES_PER_PAGE: usize = 8;

fn port_key(port: Port) -> String {
    match port.kind {
        PortKind::Remote => format!("port-remote-{}", port.index + 1),
        PortKind::GameCube => format!("port-gamecube-{}", port.index + 1),
    }
}

/// `port`'s card shows something that isn't saved yet.
fn controls_page_pending(settings: &Settings, port: Port) -> bool {
    settings.saved_controls.as_ref().is_ok_and(|saved| {
        let (saved, now) = (&saved.ports, &settings.controls.ports);
        saved.source(port) != now.source(port)
            || (port.kind == PortKind::Remote
                && (saved.extension[port.index] != now.extension[port.index]
                    || saved.motion_plus[port.index] != now.motion_plus[port.index]
                    || saved.own_accessory[port.index] != now.own_accessory[port.index]))
    })
}

const ON_OFF: [(bool, &str); 2] = [(false, "Off"), (true, "On")];

/// A controller page's rows ([`Page::controls`]).
fn controls_rows(
    page: Page,
    saved: &Controls,
    edited: &Controls,
    capturing: Option<&'static str>,
) -> Vec<Row> {
    let on_off = || {
        ON_OFF
            .iter()
            .map(|(on, name)| (json!(on), (*name).to_owned()))
            .collect::<Vec<_>>()
    };
    match page {
        Page::Remotes => {
            let mut rows = vec![
                choice_row(
                    "real_remotes",
                    "Real Wii Remotes",
                    on_off(),
                    json!(edited.real_remotes),
                    json!(saved.real_remotes),
                ),
                choice_row(
                    "remote_orientation",
                    "Gamepad held",
                    binds::ORIENTATIONS
                        .iter()
                        .map(|(value, name)| (json!(value), (*name).to_owned()))
                        .collect(),
                    json!(edited.remote_orientation),
                    json!(saved.remote_orientation),
                ),
                choice_row(
                    "swing_strength",
                    "Mouse swing strength",
                    binds::SWING_STRENGTHS
                        .iter()
                        .map(|n| (json!(n), format!("{n}×")))
                        .collect(),
                    json!(edited.swing_strength),
                    json!(saved.swing_strength),
                ),
            ];
            let notes = [
                "Scan for real Remotes over Bluetooth when a game starts.",
                "Learn the pointer's mapping while you play (experimental).",
                "How a gamepad's motion sensor maps onto the Remote.",
                "How hard a mouse swing shakes the Remote.",
            ];
            for (row, note) in rows.iter_mut().zip(notes) {
                row.note = Some(note.into());
            }
            rows
        }
        Page::Keys => binds::key_destinations()
            .map(|(dest, _)| {
                let key = |controls: &Controls| controls.keyboard.get(dest).cloned();
                let now = key(edited).unwrap_or_default();
                let mut row = choice_row(
                    dest,
                    binds::destination_label(dest),
                    vec![(json!(now), binds::key_label(&now))],
                    json!(now),
                    json!(key(saved).unwrap_or_default()),
                );
                if capturing == Some(dest) {
                    row.selected_label = "Press a key…".into();
                    row.pending = true;
                }
                let clashes = edited.key_clashes(dest);
                if !clashes.is_empty() {
                    row.note = Some(format!("Also bound to {}.", clashes.join(", ")));
                }
                row
            })
            .collect(),
        Page::Pad => binds::pad_destinations()
            .map(|(dest, _)| {
                let input = |controls: &Controls| controls.controller.get(dest).cloned();
                choice_row(
                    dest,
                    binds::destination_label(dest),
                    binds::PAD
                        .iter()
                        .map(|input| (json!(input), binds::pad_label(input).to_owned()))
                        .collect(),
                    json!(input(edited)),
                    json!(input(saved)),
                )
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Applies one controller row's choice.
fn set_control(controls: &mut Controls, key: &str, value: Value) {
    match key {
        "real_remotes" => controls.real_remotes = value.as_bool().unwrap_or(false),
        "remote_orientation" => {
            if let Some(orientation) = value.as_str() {
                controls.remote_orientation = orientation.to_owned();
            }
        }
        "swing_strength" => controls.swing_strength = value.as_f64().unwrap_or(1.0),
        _ => {
            if let (Some(input), Some(bound)) = (value.as_str(), controls.controller.get_mut(key)) {
                *bound = input.to_owned();
            }
        }
    }
}

fn stat_key(stat: Stat) -> &'static str {
    match stat {
        Stat::Fps => "overlay_stat_fps",
        Stat::Fields => "overlay_stat_fields",
        Stat::Speed => "overlay_stat_speed",
        Stat::FrameTime => "overlay_stat_frame_time",
        Stat::Audio => "overlay_stat_audio",
        Stat::Fallback => "overlay_stat_fallback",
    }
}

/// A row of choices that isn't a display setting, drawn and stepped like one; `before` is the
/// saved value, so the row shows as pending when they differ.
pub(crate) fn choice_row(
    key: &'static str,
    label: &'static str,
    choices: Vec<(Value, String)>,
    selected: Value,
    before: Value,
) -> Row {
    let selected_label = choices
        .iter()
        .find(|(value, _)| *value == selected)
        .map_or_else(String::new, |(_, name)| name.clone());
    Row {
        key,
        label,
        pending: selected != before,
        selected,
        selected_label,
        choices,
        note: None,
        locked: false,
        restart: "",
    }
}

/// The Disc page's rows.
fn disc_rows(saved: &Disc, edited: &Disc) -> Vec<Row> {
    let mut memory = vec![(json!("auto"), "Auto".to_owned())];
    memory.extend(CACHE_SIZES.iter().map(|&n| {
        let name = match n {
            0 => "Off".to_owned(),
            n if n >= 1024 => format!("{} GB", n / 1024),
            n => format!("{n} MB"),
        };
        (json!(n), name)
    }));
    memory.push((json!("whole"), "Whole disc".to_owned()));
    let mut memory = choice_row(
        "game_memory",
        "Memory for game data",
        memory,
        edited.memory(),
        saved.memory(),
    );
    memory.note = Some(
        "How much of a disc stays in memory, so that games load faster. Auto picks an amount \
         that suits this computer."
            .into(),
    );
    vec![
        memory,
        choice_row(
            "auto_resume",
            "Resume where you left off",
            vec![
                (json!(false), "Off".to_owned()),
                (json!(true), "On".to_owned()),
            ],
            json!(!edited.resume_off),
            json!(!saved.resume_off),
        ),
    ]
}

/// The overlay page's rows, as display rows so they draw and step the same way.
fn overlay_rows(saved: &Overlay, edited: &Overlay) -> Vec<Row> {
    let row = choice_row;
    let on_off = || {
        vec![
            (json!(false), "Off".to_owned()),
            (json!(true), "On".to_owned()),
        ]
    };
    let mut rows = vec![
        row(
            "overlay_shown",
            "Overlay",
            on_off(),
            json!(edited.shown),
            json!(saved.shown),
        ),
        row(
            "overlay_shortcut",
            "Shortcut",
            overlay::SHORTCUTS
                .iter()
                .map(|key| (json!(key), key.to_uppercase()))
                .collect(),
            json!(edited.shortcut),
            json!(saved.shortcut),
        ),
        row(
            "overlay_corner",
            "Corner",
            Corner::ALL
                .iter()
                .map(|corner| (json!(corner), corner.label().to_owned()))
                .collect(),
            json!(edited.corner),
            json!(saved.corner),
        ),
        row(
            "overlay_size",
            "Size",
            Size::ALL
                .iter()
                .map(|size| (json!(size), size.label().to_owned()))
                .collect(),
            json!(edited.size),
            json!(saved.size),
        ),
        row(
            "overlay_opacity",
            "Background",
            (0..=10)
                .map(|n| (json!(n * 10), format!("{} %", n * 10)))
                .collect(),
            json!(edited.opacity),
            json!(saved.opacity),
        ),
    ];
    for stat in Stat::ALL {
        rows.push(row(
            stat_key(stat),
            stat.label(),
            on_off(),
            json!(edited.stats.contains(&stat)),
            json!(saved.stats.contains(&stat)),
        ));
    }
    rows
}

/// Applies one overlay row's choice.
fn set_overlay(overlay: &mut Overlay, key: &str, value: Value) {
    match key {
        "overlay_shown" => overlay.shown = value.as_bool().unwrap_or(false),
        "overlay_shortcut" => {
            if let Some(key) = value.as_str() {
                overlay.shortcut = key.to_owned();
            }
        }
        "overlay_corner" => overlay.corner = serde_json::from_value(value).unwrap_or_default(),
        "overlay_size" => overlay.size = serde_json::from_value(value).unwrap_or_default(),
        "overlay_opacity" => {
            overlay.opacity = value.as_u64().map_or(overlay.opacity, |n| n.min(100) as u8);
        }
        _ => {
            if let Some(stat) = Stat::ALL.into_iter().find(|&stat| stat_key(stat) == key)
                && value.as_bool() != Some(overlay.stats.contains(&stat))
            {
                overlay.toggle_stat(stat);
            }
        }
    }
}

/// Runs `f` on the open settings menu.
pub(crate) fn with<H: Host>(f: impl Fn(&mut Settings) + 'static) -> impl Fn(&mut H) + 'static {
    move |s: &mut H| {
        if let Some(settings) = s.settings_mut() {
            let before = (settings.page, settings.rows_page, settings.sound.mute);
            f(settings);
            if settings.page != before.0 {
                cue::play(Cue::Screen);
            } else if settings.rows_page != before.1 {
                let forward = settings.rows_page > before.1;
                cue::play(Cue::Page { forward });
            } else if settings.sound.mute != before.2 {
                cue::play(Cue::Toggle { on: before.2 });
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::host::Navigate;
    use crate::menu::{Poll, State, Tile};
    use alchemii_gui::display::{Gpu, Surface, Upscaler, Values};
    use rune::{Env, Key, KeyEvent, Runtime};
    use std::sync::{Arc, Mutex};

    /// The files a fake platform keeps: the settings file and the configuration's sound.
    #[derive(Default)]
    pub(crate) struct Files {
        settings: Value,
        sound: Sound,
        display_saves: usize,
        sound_saves: usize,
        overlay: Overlay,
        pub(crate) dsu: Vec<DsuServerConfig>,
        pub(crate) dsu_status: Vec<DsuServerStatus>,
        /// The only addresses the phone page asks; none unless a test sets one.
        pub(crate) phones: Vec<(String, u16)>,
        disc: Disc,
        /// Gamepad steps for the menu's next poll.
        pub(crate) pad_steps: Vec<Navigate>,
        pub(crate) phone_point: Option<Option<[f32; 2]>>,
        /// The player's own Wii Menu; None is a platform without one.
        pub(crate) wii_menu: Option<crate::main_screen::WiiMenu>,
        /// The title the player waits for.
        pub(crate) getting_ready: Option<crate::menu::GettingReady>,
        /// What the menu asked for about the Wii Menu.
        pub(crate) wii_menu_asked: Vec<String>,
        /// Repeat the same library notification on each poll.
        refresh: bool,
        /// Games on the menu.
        games: usize,
        /// A game's page shows a banner.
        banner: bool,
        /// Instead of `games` plain ones.
        library: Vec<Tile>,
        folders: Vec<String>,
        busy: Option<String>,
        news: Vec<String>,
        /// Offers every action and tool a platform can.
        full: bool,
        /// The games can be recorded, or why not.
        pub(crate) records: Option<Result<(), String>>,
        /// The keys that were played.
        pub(crate) played: Vec<String>,
        /// Optional raw 96 × 32 RGBA samples for design captures.
        banners: Option<std::path::PathBuf>,
        /// The controller settings; None is a platform without them.
        pub(crate) controls: Option<Controls>,
        #[cfg(not(target_arch = "wasm32"))]
        pub(crate) game_window: crate::menu::GameWindow,
        /// A game's process is there.
        pub(crate) running: bool,
        /// What the last game's end has to say.
        #[cfg(not(target_arch = "wasm32"))]
        pub(crate) notice: Option<crate::menu::Notice>,
        /// Why the menu asked to start afresh, each time.
        #[cfg(not(target_arch = "wasm32"))]
        restarts: Vec<String>,
    }

    struct Fake {
        files: Arc<Mutex<Files>>,
        capabilities: Capabilities,
        offered: Offered,
    }

    impl Menu for Fake {
        #[cfg(not(target_arch = "wasm32"))]
        fn restart(&mut self, reason: &str) -> bool {
            self.files.lock().unwrap().restarts.push(reason.to_owned());
            true
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn notice(&mut self) -> Option<crate::menu::Notice> {
            self.files.lock().unwrap().notice.take()
        }

        fn panel(&mut self, kind: crate::panels::Kind) -> Result<crate::panels::Content, String> {
            use crate::panels::{Content, Kind};
            match kind {
                Kind::Dsu(..) => Ok(Content::Dsu {
                    touch: Some([54, 102]),
                }),
                Kind::Log => Ok(Content::Log(
                    (1..=20)
                        .map(|n| format!("Compiling game module {n} of 24…"))
                        .collect(),
                )),
                _ => Err("Unsupported test page".into()),
            }
        }

        fn tiles(&mut self) -> Vec<Tile> {
            let files = self.files.lock().unwrap();
            if !files.library.is_empty() {
                return files.library.clone();
            }
            (0..files.games)
                .map(|n| Tile {
                    key: format!("game{n}"),
                    banner: files
                        .banners
                        .as_ref()
                        .and_then(|dir| std::fs::read(dir.join(format!("sample{n}.rgba"))).ok()),
                    name: format!("Game {n}"),
                    kept_place: n == 5,
                    ..Tile::default()
                })
                .collect()
        }
        fn play(&mut self, key: &str) -> Result<(), String> {
            self.files.lock().unwrap().played.push(key.to_owned());
            Ok(())
        }
        fn offers_wii_menu(&self) -> bool {
            self.files.lock().unwrap().wii_menu.is_some()
        }
        fn wii_menu(&mut self) -> crate::main_screen::WiiMenu {
            let files = self.files.lock().unwrap();
            files.wii_menu.clone().unwrap_or_default()
        }
        fn getting_ready(&self) -> Option<crate::menu::GettingReady> {
            self.files.lock().unwrap().getting_ready.clone()
        }
        fn stop_waiting(&mut self) -> Result<(), String> {
            self.files.lock().unwrap().getting_ready = None;
            Ok(())
        }
        fn find_wii_menu(&mut self, place: Option<std::path::PathBuf>) {
            use crate::main_screen::WiiMenu;
            let mut files = self.files.lock().unwrap();
            let (state, asked) = match place {
                Some(place) => (WiiMenu::Looking, format!("find {}", place.display())),
                None => (WiiMenu::Unknown, "forget".into()),
            };
            files.wii_menu = Some(state);
            files.wii_menu_asked.push(asked);
        }
        fn install_wii_menu(&mut self) -> Result<(), String> {
            let mut files = self.files.lock().unwrap();
            files.wii_menu = Some(crate::main_screen::WiiMenu::Installing {
                stage: "Reading disc".into(),
                progress: None,
            });
            files.wii_menu_asked.push("install".into());
            Ok(())
        }
        fn choose_main_screen(
            &mut self,
            main: crate::main_screen::MainScreen,
        ) -> Result<(), String> {
            let asked = format!("choose {}", main.name());
            self.files.lock().unwrap().wii_menu_asked.push(asked);
            Ok(())
        }
        fn fresh_starts(&self) -> bool {
            true
        }
        fn records(&self) -> bool {
            self.files.lock().unwrap().records.is_some()
        }
        fn check_record(&mut self, _: &str) -> Result<(), String> {
            self.files.lock().unwrap().records.clone().unwrap()
        }
        fn add(&mut self, _: Vec<std::path::PathBuf>) -> Result<(), String> {
            Ok(())
        }
        fn remove(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn extensions(&self) -> &'static [&'static str] {
            &["iso"]
        }
        fn title(
            &mut self,
            _: &str,
        ) -> Option<std::sync::mpsc::Receiver<crate::menu::title::Title>> {
            use crate::menu::{TilePicture, title};
            if !self.files.lock().unwrap().banner {
                return None;
            }
            let (send, coming) = std::sync::mpsc::channel();
            let [w, h] = title::SIZE;
            let still = crate::screens::picture(0, w, h);
            let picture = TilePicture { still, icon: None };
            let title = title::Title {
                picture,
                sound: None,
            };
            send.send(title).unwrap();
            Some(coming)
        }
        fn rebuilds(&self) -> bool {
            self.files.lock().unwrap().full
        }
        fn offers(&self, kind: crate::panels::Kind) -> bool {
            use crate::panels::Kind;
            matches!(kind, Kind::Log | Kind::Dsu(..)) && self.files.lock().unwrap().full
        }
        #[cfg(not(target_arch = "wasm32"))]
        fn native_handoff(&self) -> bool {
            true
        }

        fn poll(&mut self) -> Poll {
            let mut files = self.files.lock().unwrap();
            Poll {
                changed: files.refresh,
                busy: files.busy.clone(),
                messages: std::mem::take(&mut files.news),
                #[cfg(not(target_arch = "wasm32"))]
                game_window: files.game_window,
                running: files.running,
                ..Poll::default()
            }
        }
        fn folders(&self) -> Vec<String> {
            self.files.lock().unwrap().folders.clone()
        }
        fn add_folder(&mut self, folder: std::path::PathBuf) -> Result<(), String> {
            let folder = folder.display().to_string();
            self.files.lock().unwrap().folders.push(folder);
            Ok(())
        }
        fn remove_folder(&mut self, folder: usize) -> Result<(), String> {
            self.files.lock().unwrap().folders.remove(folder);
            Ok(())
        }
        fn settings(&mut self) -> Result<Data, String> {
            let files = self.files.lock().unwrap();
            // As the CLI reads it: the settings file through the shared model. The browser
            // keeps `pacing` beside it, as the web menu does.
            let mut display =
                Preferences::read(&files.settings, Values::new(), Values::new(), None, |_| {});
            if let Some(pacing) = files.settings.get("pacing") {
                display.global.insert("pacing".into(), pacing.clone());
            }
            Ok(Data {
                display,
                capabilities: self.capabilities.clone(),
                packs: vec!["Pack".into()],
                sound: files.sound,
                overlay: files.overlay.clone(),
                dsu: DsuData {
                    servers: files.dsu.clone(),
                    ..DsuData::default()
                },
                disc: files.disc,
                offered: self.offered,
            })
        }
        fn save_display(&mut self, edits: &Edits) -> Result<(), String> {
            let mut files = self.files.lock().unwrap();
            display::update(&mut files.settings, None, edits);
            files.display_saves += 1;
            Ok(())
        }
        fn save_sound(&mut self, sound: Sound) -> Result<(), String> {
            let mut files = self.files.lock().unwrap();
            files.sound = sound;
            files.sound_saves += 1;
            Ok(())
        }
        fn save_dsu(&mut self, servers: &[DsuServerConfig]) -> Result<(), String> {
            // The runtime's own check, as the CLI's save runs it.
            crate::host::dsu::validate_for_apply(servers).map_err(|error| error.to_string())?;
            self.files.lock().unwrap().dsu = servers.to_vec();
            Ok(())
        }
        fn dsu_status(&mut self) -> Vec<DsuServerStatus> {
            self.files.lock().unwrap().dsu_status.clone()
        }
        fn phone_plan(&mut self, _: &[DsuServerConfig]) -> dsu::scan::Plan {
            dsu::scan::Plan {
                addresses: self.files.lock().unwrap().phones.clone(),
                ..dsu::scan::Plan::default()
            }
        }
        fn level_phone(&mut self, server: usize, slot: usize) -> Result<String, String> {
            Ok(format!("Level {server} {slot}"))
        }
        fn save_disc(&mut self, disc: Disc) -> Result<(), String> {
            self.files.lock().unwrap().disc = disc;
            Ok(())
        }
        fn phone_point(&mut self) -> Option<Option<[f32; 2]>> {
            self.files.lock().unwrap().phone_point.take()
        }
        fn pads(&mut self) -> Option<Vec<Navigate>> {
            Some(std::mem::take(&mut self.files.lock().unwrap().pad_steps))
        }
        fn controls(&mut self) -> Result<Controls, String> {
            let files = self.files.lock().unwrap();
            files.controls.clone().ok_or_else(|| "none".into())
        }
        fn save_controls(&mut self, controls: &Controls) -> Result<(), String> {
            // As the file stores it.
            let mut config = serde_json::Map::new();
            controls.write(&mut config);
            self.files.lock().unwrap().controls = Some(Controls::read(&Value::Object(config)));
            Ok(())
        }
        fn sources(&mut self) -> Sources {
            Sources {
                gamepads: vec![Some(alchemii_gui::ports::Gamepad {
                    name: "DualSense Wireless Controller".into(),
                    guid: "050000004c050000e60c000000016800".into(),
                    motion: true,
                })],
                keyboard: true,
                real_remote_support: true,
                ..Sources::default()
            }
        }
        fn save_overlay(&mut self, overlay: &Overlay) -> Result<(), String> {
            // As the file stores it.
            self.files.lock().unwrap().overlay = Overlay::from_value(Some(&overlay.to_value()));
            Ok(())
        }
    }

    /// Every screen of the home menu (see `screens.rs`), with made-up games.
    pub(crate) fn tour(visit: &mut impl crate::screens::Visit) {
        use crate::menu::GameWindow;
        use crate::panels::Kind;
        let (_, mut rt) = open(metal_like());
        click(&mut rt, "settings-menu");
        visit.see(&mut rt, "home-empty");

        const NAMES: [&str; 12] = [
            "Harbour Lights",
            "Kite Club",
            "Moss and Marble",
            "Paper Rally",
            "The Long Winter Road to Everness: Complete Edition",
            "Tin Orchestra",
            "Lantern Bay",
            "Sky Post",
            "Turnip Town",
            "Night Ferry",
            "Copper Valley",
            "Pocket Regatta",
        ];
        let library = (0..40)
            .map(|n| Tile {
                key: format!("game{n}"),
                name: NAMES[n % NAMES.len()].into(),
                detail: "Wii disc · TEST01".into(),
                picture: (n % 5 != 3).then(|| {
                    let [w, h] = crate::cover::SIZE;
                    Arc::new(crate::menu::TilePicture {
                        still: crate::screens::picture(n, w, h),
                        icon: None,
                    })
                }),
                last_played: (n < 8).then_some(1_797_700_000),
                play_seconds: if n < 8 { 7_400 } else { 0 },
                needs_build: matches!(n, 1..=3),
                kept_place: n == 5,
                unavailable: match n {
                    3 => Some("Build failed".into()),
                    4 => Some("Its disc file is missing".into()),
                    _ => None,
                },
                status: if n == 1 { "Compiling 37%" } else { "" }.into(),
                progress: (n == 1).then_some(0.37),
                ..Tile::default()
            })
            .collect();
        let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 0);
        {
            let mut files = files.lock().unwrap();
            files.library = library;
            files.controls = Some(Controls::default());
            files.full = true;
            files.refresh = true;
        }
        rt.frame(1. / 60.);
        files.lock().unwrap().refresh = false;
        click(&mut rt, "settings-menu");
        visit.see(&mut rt, "home");
        rt.update(|s, _| s.turn(true));
        visit.see(&mut rt, "home-second");
        rt.update(|s, _| s.go_to_page(s.pages() - 1));
        visit.see(&mut rt, "home-last");
        rt.update(|s, _| s.go_to_page(0));
        crate::design::settle(&mut rt);
        press(&mut rt, Key::Down);
        press(&mut rt, Key::Right);
        visit.see(&mut rt, "home-focus");
        rt.state.focus.hide();
        {
            use crate::main_screen::WiiMenu;
            let set = |to| files.lock().unwrap().wii_menu = to;
            // What a platform without a Wii Menu shows.
            click(&mut rt, "title-menu");
            visit.see(&mut rt, "title-home-open");
            press(&mut rt, Key::Escape);
            rt.state.focus.hide();
            set(Some(WiiMenu::Unknown));
            rt.frame(1. / 60.);
            visit.see(&mut rt, "main-choice");
            rt.state.focus.show("title-menu");
            rt.invalidate();
            visit.see(&mut rt, "main-choice-focus");
            click(&mut rt, "title-menu");
            visit.see(&mut rt, "main-choice-open");
            click(&mut rt, "title-home-add");
            rt.state.focus.hide();
            visit.see(&mut rt, "main-where");
            for (state, name) in [
                (WiiMenu::Looking, "main-looking"),
                (
                    WiiMenu::Found {
                        disc: NAMES[4].into(),
                        note: String::new(),
                    },
                    "main-found",
                ),
                (WiiMenu::Missing, "main-missing"),
                (
                    WiiMenu::Installing {
                        stage: "Compiling 37%".into(),
                        progress: Some(0.37),
                    },
                    "main-installing",
                ),
                (
                    WiiMenu::Failed {
                        reason: "The disc could not be read to its end.".into(),
                        installed: false,
                    },
                    "main-failed",
                ),
                (
                    WiiMenu::Failed {
                        reason: "Its files are here, but its build failed.".into(),
                        installed: true,
                    },
                    "main-build-failed",
                ),
            ] {
                set(Some(state.clone()));
                rt.frame(1. / 60.);
                visit.see(&mut rt, name);
                if matches!(state, WiiMenu::Installing { .. }) {
                    press(&mut rt, Key::Escape);
                    visit.see(&mut rt, "main-installing-hidden");
                    click(&mut rt, "title-menu");
                    visit.see(&mut rt, "main-installing-open");
                    click(&mut rt, "title-home-add");
                    rt.state.focus.hide();
                }
            }
            press(&mut rt, Key::Escape);
            set(Some(WiiMenu::Ready {
                key: "wii-menu".into(),
            }));
            rt.frame(1. / 60.);
            click(&mut rt, "title-menu");
            visit.see(&mut rt, "main-ready-open");
            press(&mut rt, Key::Escape);
            rt.state.focus.hide();
            set(None);
            rt.frame(1. / 60.);
        }
        for (stage, progress, name) in [
            ("Compiling 37%", Some(0.37), "waiting"),
            ("Finding code", None, "waiting-long"),
        ] {
            files.lock().unwrap().getting_ready = Some(crate::menu::GettingReady {
                name: NAMES[if progress.is_some() { 1 } else { 4 }].into(),
                stage: stage.into(),
                progress,
            });
            rt.frame(1. / 60.);
            visit.see(&mut rt, name);
        }
        files.lock().unwrap().getting_ready = None;
        rt.frame(1. / 60.);
        for (game, name) in [
            (0, "game"),
            (1, "game-building"),
            (3, "game-failed"),
            (4, "game-missing"),
        ] {
            rt.update(|s, _| s.open_game(game));
            visit.see(&mut rt, name);
            if game == 0 {
                files.lock().unwrap().banner = true;
                press(&mut rt, Key::Escape);
                rt.update(|s, _| s.open_game(game));
                visit.see(&mut rt, "game-banner");
                files.lock().unwrap().records = Some(Ok(()));
                rt.invalidate();
                visit.see(&mut rt, "game-record");
                files.lock().unwrap().records = None;
                rt.invalidate();
                crate::design::settle(&mut rt);
                click(&mut rt, "menu-remove");
                visit.see(&mut rt, "game-remove");
                press(&mut rt, Key::Escape);
            }
            press(&mut rt, Key::Escape);
        }
        click(&mut rt, "mail");
        visit.see(&mut rt, "messages-empty");
        press(&mut rt, Key::Escape);
        click(&mut rt, "options");
        click(&mut rt, "settings-folders");
        visit.see(&mut rt, "folders-empty");
        press(&mut rt, Key::Escape);
        press(&mut rt, Key::Escape);
        {
            let mut files = files.lock().unwrap();
            files.busy = Some("Reading Harbour Lights…".into());
            files.folders = (1..=9)
                .map(|n| format!("/Volumes/Games/Shelf {n}/Backups of my own discs"))
                .collect();
            files.news = (1..=8)
                .map(|n| {
                    if n == 7 {
                        "Kite Club couldn't be built: the disc image ends early. Copy the disc \
                         again, then press Retry on its page."
                            .into()
                    } else {
                        format!("{} is ready to play.", NAMES[n])
                    }
                })
                .collect();
        }
        rt.frame(1. / 60.);
        visit.see(&mut rt, "home-busy");
        files.lock().unwrap().busy = None;
        click(&mut rt, "mail");
        visit.see(&mut rt, "messages");
        press(&mut rt, Key::Escape);
        click(&mut rt, "options");
        click(&mut rt, "settings-folders");
        visit.see(&mut rt, "folders");
        click(&mut rt, "folder-remove-1");
        visit.see(&mut rt, "folder-remove");
        press(&mut rt, Key::Escape);
        press(&mut rt, Key::Escape);
        press(&mut rt, Key::Escape);
        rt.update(|s, _| s.open_panel(Kind::Log));
        visit.see(&mut rt, "tool-log");
        press(&mut rt, Key::Escape);
        rt.update(|s, _| s.open_panel(Kind::Dsu(0, 0)));
        visit.see(&mut rt, "tool-dsu");
        press(&mut rt, Key::Escape);

        click(&mut rt, "options");
        visit.see(&mut rt, "options");
        press(&mut rt, Key::Down);
        press(&mut rt, Key::Right);
        visit.see(&mut rt, "options-focus");
        rt.state.focus.hide();
        let page = |rt: &mut Runtime<State>, page: Page, rows: usize| {
            let settings = rt.state.settings.as_mut().unwrap();
            settings.page = page;
            settings.rows_page = rows;
            rt.invalidate();
            rt.frame(1. / 60.);
        };
        for (at, rows, name) in [
            (Page::Display, 0, "display"),
            (Page::Display, 1, "display-2"),
            (Page::Sound, 0, "sound"),
            (Page::Sounds, 0, "sounds"),
            (Page::Overlay, 0, "overlay"),
            (Page::Overlay, 1, "overlay-2"),
            (Page::Disc, 0, "disc"),
            (Page::Controls, 0, "controls"),
            (Page::Pad, 0, "buttons"),
            (Page::Keys, 0, "keys"),
            (Page::Remotes, 0, "remotes"),
            (Page::Controllers, 0, "servers-empty"),
            (Page::Port(Port::remote(0)), 0, "port-remote"),
            (Page::Port(Port::gamecube(1)), 0, "port-gamecube"),
        ] {
            page(&mut rt, at, rows);
            visit.see(&mut rt, name);
            if at == Page::Port(Port::remote(0)) {
                click(&mut rt, "port-extension");
                click(&mut rt, "port-motion-plus");
                visit.see(&mut rt, "motion-plus-picker");
                click(&mut rt, "settings-back");
                visit.see(&mut rt, "motion-plus-cards");
                click(&mut rt, "settings-back");
            }
            if at == Page::Display && rows == 0 {
                click(&mut rt, "setting-display_filter-next");
                press(&mut rt, Key::Down);
                visit.see(&mut rt, "display-changed");
                rt.state.focus.hide();
                rt.state.settings.as_mut().unwrap().edits.clear();
            }
            if at == Page::Disc {
                rt.state.focus.show("setting-game_memory");
                visit.see(&mut rt, "disc-note");
                rt.state.focus.hide();
            }
            if at == Page::Keys {
                click(&mut rt, "setting-b");
                visit.see(&mut rt, "keys-press");
                press(&mut rt, Key::Escape);
            }
        }
        rt.update(|_, tx| {
            tx.scroll_center(format!("{}dialog-1", crate::sounds::PREFIX));
        });
        page(&mut rt, Page::Controllers, 0);
        click(&mut rt, "dsu-add");
        click(&mut rt, "dsu-host");
        visit.see(&mut rt, "server");
        rt.state.settings.as_mut().unwrap().typing = None;
        page(&mut rt, Page::Controllers, 0);
        visit.see(&mut rt, "servers");
        page(&mut rt, Page::Slot(0, 0), 0);
        visit.see(&mut rt, "slot");
        page(&mut rt, Page::Controls, 0);
        rt.state.settings.as_mut().unwrap().error =
            Some("The settings file couldn't be written: the disk is full.".into());
        rt.invalidate();
        visit.see(&mut rt, "controls-error");
        {
            let settings = rt.state.settings.as_mut().unwrap();
            settings.error = None;
            settings.dsu.clear();
        }
        crate::phone::tests::tour(&files, &mut rt, visit);
        press(&mut rt, Key::Escape);
        press(&mut rt, Key::Escape);
        crate::design::settle(&mut rt);
        click(&mut rt, "slot1");
        files.lock().unwrap().game_window = GameWindow::Booting;
        crate::design::settle(&mut rt);
        visit.see(&mut rt, "loading");
    }

    pub(crate) fn metal_like() -> Capabilities {
        let surface = Surface {
            vsync_on: true,
            vsync_off: true,
        };
        Capabilities {
            upscaler: Upscaler::Fsr1,
            gpu: Some(Gpu {
                max_texture_size: 16_384,
                samples: vec![1, 2, 4, 8],
                anisotropy: true,
                surface: surface.clone(),
            }),
            software: surface,
        }
    }

    pub(crate) fn open(capabilities: Capabilities) -> (Arc<Mutex<Files>>, Runtime<State>) {
        open_with(capabilities, Offered::DESKTOP, 0)
    }

    pub(crate) fn open_with(
        capabilities: Capabilities,
        offered: Offered,
        games: usize,
    ) -> (Arc<Mutex<Files>>, Runtime<State>) {
        let files = Arc::new(Mutex::new(Files {
            settings: json!({}),
            games,
            ..Files::default()
        }));
        let fake = Fake {
            files: files.clone(),
            capabilities,
            offered,
        };
        let (app, _) = crate::menu::app(Box::new(fake));
        let mut rt = app.headless_runtime((1280.0, 800.0), Env::new(false, 2.0));
        rt.frame(0.0);
        rt.click("options");
        rt.frame(1.0 / 60.0);
        (files, rt)
    }

    pub(crate) fn shown(rt: &Runtime<State>, key: &str) -> bool {
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(key) && !e.exiting)
    }

    pub(crate) fn click(rt: &mut Runtime<State>, key: &str) {
        rt.click(key);
        rt.frame(1.0 / 60.0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn launch_covers_the_menu_through_boot_and_return_then_reveals_it() {
        use crate::menu::GameWindow;
        let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 1);
        rt.state.close_settings();
        rt.frame(1.0 / 60.0);
        click(&mut rt, "slot1");
        assert!(shown(&rt, "launch-fade"));

        files.lock().unwrap().game_window = GameWindow::Booting;
        for _ in 0..20 {
            rt.frame(1.0 / 60.0);
        }
        assert!(shown(&rt, "launch-fade"));

        files.lock().unwrap().game_window = GameWindow::Presented;
        rt.frame(1.0 / 60.0);
        files.lock().unwrap().game_window = GameWindow::Returning(None);
        rt.frame(1.0 / 60.0);
        assert!(shown(&rt, "launch-fade"));

        files.lock().unwrap().game_window = GameWindow::Idle;
        for _ in 0..20 {
            rt.frame(1.0 / 60.0);
        }
        assert!(!shown(&rt, "launch-fade"));
        // Controller polls continue after a title exits. Only the colon may
        // change on the resting menu, even with a 120 Hz display.
        crate::design::settle(&mut rt);
        files.lock().unwrap().refresh = true;
        let drawn = (0..240).filter(|_| rt.frame(1. / 120.)).count();
        assert!(drawn <= 4, "{drawn} redraws on the idle menu");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_menu_is_back_while_the_last_game_still_writes_and_the_next_one_waits() {
        use crate::menu::GameWindow;
        let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 2);
        rt.state.close_settings();
        let frames = |rt: &mut Runtime<State>, n| {
            for _ in 0..n {
                rt.frame(1. / 60.);
            }
        };
        let to = |window| {
            let mut files = files.lock().unwrap();
            files.game_window = window;
            files.running = !matches!(window, GameWindow::Idle);
        };
        frames(&mut rt, 1);
        click(&mut rt, "slot1");
        frames(&mut rt, 40);
        assert_eq!(files.lock().unwrap().played.len(), 1);
        to(GameWindow::Presented);
        frames(&mut rt, 2);

        // Another game comes next: the menu does not show itself.
        to(GameWindow::Switching(None));
        frames(&mut rt, 60);
        assert!(shown(&rt, "launch-fade"));
        to(GameWindow::Booting);
        frames(&mut rt, 2);
        to(GameWindow::Presented);
        frames(&mut rt, 2);

        // This time the menu does, before the game's process is gone.
        to(GameWindow::Returning(None));
        frames(&mut rt, 60);
        assert!(!shown(&rt, "launch-fade"));
        // The same game again.
        click(&mut rt, "slot1");
        frames(&mut rt, 60);
        assert!(shown(&rt, "launch-fade"));
        assert_eq!(files.lock().unwrap().played.len(), 1, "it is still writing");
        to(GameWindow::Idle);
        frames(&mut rt, 2);
        assert_eq!(files.lock().unwrap().played.len(), 2);
    }

    /// Plays a game to its end with the menu's window refused `tries` times. Returns what the
    /// menu knows and, for each half second after the game's process has gone, how many
    /// refusals are left.
    #[cfg(not(target_arch = "wasm32"))]
    fn back_without_memory(tries: u32) -> (Arc<Mutex<Files>>, Runtime<State>, Vec<u32>) {
        use crate::menu::GameWindow;
        let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 1);
        rt.state.close_settings();
        let to = |window, running| {
            let mut files = files.lock().unwrap();
            files.game_window = window;
            files.running = running;
        };
        let wait = |rt: &mut Runtime<State>, seconds: u32| {
            for _ in 0..seconds * 60 {
                rt.frame(1. / 60.);
            }
        };
        click(&mut rt, "slot1");
        wait(&mut rt, 1);
        to(GameWindow::Presented, true);
        wait(&mut rt, 1);
        rt.state.handoff.refuse(tries);
        to(GameWindow::Returning(None), true);
        wait(&mut rt, 5);
        // The first try is for a quick return. The others wait for the game's memory.
        assert_eq!(rt.state.handoff.refusals_left(), tries - 1);
        to(GameWindow::Idle, false);
        let left = (0..30)
            .map(|_| {
                for _ in 0..30 {
                    rt.frame(1. / 60.);
                }
                rt.state.handoff.refusals_left()
            })
            .collect();
        (files, rt, left)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_menu_tries_for_its_window_until_there_is_memory_for_it() {
        let (files, mut rt, left) = back_without_memory(4);
        assert_eq!(left[0], 2, "the game's end is the time to try again");
        assert_eq!(left.last(), Some(&0));
        assert_eq!(rt.state.handoff.missing(), None);
        assert_eq!(files.lock().unwrap().restarts.len(), 0);
        assert!(rt.take_shell_request().is_none());
        // Nothing is left of it: the next game starts as ever.
        click(&mut rt, "slot1");
        for _ in 0..60 {
            rt.frame(1. / 60.);
        }
        assert_eq!(files.lock().unwrap().played.len(), 2);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_menu_that_gets_no_window_starts_afresh_once() {
        let (files, mut rt, left) = back_without_memory(1000);
        // 10 seconds, and the 5 after it that this test still looks on.
        assert!(
            left[17] > left[19],
            "it goes on trying until then: {left:?}"
        );
        assert_eq!(
            files.lock().unwrap().restarts,
            ["not enough memory for the window"]
        );
        assert!(rt.take_shell_request().is_some(), "the old menu closes");
    }

    /// The menu gives a starving game its window's memory, and is back if that was not enough.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_menu_gives_way_to_a_game_without_memory() {
        use crate::menu::GameWindow;
        let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 1);
        rt.state.close_settings();
        let to = |rt: &mut Runtime<State>, window| {
            let mut guard = files.lock().unwrap();
            guard.game_window = window;
            guard.running = !matches!(window, GameWindow::Idle);
            drop(guard);
            for _ in 0..30 {
                rt.frame(1. / 60.);
            }
        };
        click(&mut rt, "slot1");
        to(&mut rt, GameWindow::Idle);
        to(&mut rt, GameWindow::Booting);
        assert!(!rt.state.handoff.gave_way());
        to(&mut rt, GameWindow::Starving);
        assert!(rt.state.handoff.gave_way());
        // The refusal counts the menu's own try to open again.
        rt.state.handoff.refuse(1);
        to(&mut rt, GameWindow::Idle);
        assert_eq!(rt.state.handoff.refusals_left(), 0);
        assert!(!rt.state.handoff.gave_way());
        assert!(!shown(&rt, "launch-fade"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_menu_without_its_pictures_makes_its_window_anew_a_few_times() {
        let (_, mut rt, _) = back_without_memory(1);
        let anew = (0..10)
            .filter(|_| {
                rt.state.handoff.unpainted.set(true);
                rt.frame(1. / 60.);
                let gone = rt.state.handoff.missing().is_some();
                rt.frame(1. / 60.);
                assert_eq!(rt.state.handoff.missing(), None, "it opens again");
                rt.frame(1. / 60.);
                gone
            })
            .count();
        assert_eq!(anew, 3);
    }

    /// As with a locked screen: the window neither draws nor runs its timers.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn games_start_and_end_while_the_window_cannot_draw() {
        use crate::menu::GameWindow;
        let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 2);
        rt.state.close_settings();
        rt.frame(1. / 60.);
        rt.click("slot1");
        let locked = |rt: &mut Runtime<State>| {
            for _ in 0..4 {
                let later = std::time::Instant::now() + std::time::Duration::from_secs(1);
                rt.update(|s, tx| {
                    crate::menu::late_poll(s, later, tx);
                });
            }
        };
        let to = |window| {
            let mut files = files.lock().unwrap();
            files.game_window = window;
            files.running = !matches!(window, GameWindow::Idle);
        };
        locked(&mut rt);
        assert_eq!(files.lock().unwrap().played.len(), 1);
        for window in [
            GameWindow::Booting,
            GameWindow::Presented,
            GameWindow::Switching(None),
            GameWindow::Booting,
            GameWindow::Returning(None),
            GameWindow::Idle,
        ] {
            to(window);
            locked(&mut rt);
        }
        // The menu shows as soon as it can draw, and another game starts as ever.
        rt.frame(1. / 60.);
        assert!(!shown(&rt, "launch-fade"));
        rt.click("slot1");
        locked(&mut rt);
        assert_eq!(files.lock().unwrap().played.len(), 2);
    }

    /// With `ALCHEMII_DESIGN=<dir>` it also draws the pages.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_game_that_stopped_says_why_with_the_details_apart() {
        use crate::theme::{self, Accent, Appearance};
        let dir = crate::design::dir();
        for (name, w, h) in crate::design::SHAPES {
            let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 2);
            rt.state.close_settings();
            rt.set_viewport((w, h), 1.);
            if name == "phone" {
                theme::choose(Appearance::Dark, Accent::Blue).unwrap();
            }
            files.lock().unwrap().notice = Some(crate::menu::Notice {
                text: "The game file of Harbour Lights is not where it was. Connect the drive it \
                       is on or put it back, then start the game again."
                    .into(),
                details: vec![
                    "Game file: /Volumes/Games/Harbour Lights.wad".into(),
                    "The game’s process ended with exit status: 1.".into(),
                ],
                again: false,
            });
            crate::design::settle(&mut rt);
            let see = |rt: &mut Runtime<State>, page: &str| {
                crate::design::buttons_fit(rt, w, h, &format!("{page} at {name}"));
                if let Some(dir) = &dir {
                    crate::design::capture(rt, dir, &format!("{page}-{name}"));
                }
            };
            see(&mut rt, "notice");
            let details = |rt: &Runtime<State>| {
                rt.elements()
                    .iter()
                    .any(|e| format!("{e:?}").contains("/Volumes/Games"))
            };
            assert!(!details(&rt));
            rt.key(rune::KeyEvent {
                key: rune::Key::Left,
                mods: Default::default(),
            });
            rt.key(rune::KeyEvent {
                key: rune::Key::Enter,
                mods: Default::default(),
            });
            crate::design::settle(&mut rt);
            assert!(details(&rt), "{name}");
            see(&mut rt, "notice-details");
            rt.key(rune::KeyEvent {
                key: rune::Key::Escape,
                mods: Default::default(),
            });
            crate::design::settle(&mut rt);
            assert!(rt.state.panel.is_none());
            theme::choose(Appearance::Auto, Accent::Blue).unwrap();
        }
        if let Some(dir) = &dir {
            for (what, note) in [("start", "Loading…"), ("leave", "Saving your place…")] {
                let view = |note: &&str, _: &mut rune::Cx<&str>| {
                    rune::el()
                        .key("window")
                        .size(1280., 720.)
                        .child(crate::handoff::cover(1280., 720., 1., Some(note)))
                };
                let mut rt = Runtime::new(note, view, (1280., 720.), rune::Env::default());
                crate::design::capture(&mut rt, dir, &format!("cover-{what}"));
            }
        }
    }

    fn value(rt: &Runtime<State>, key: &str) -> String {
        let rows = rt.state.settings.as_ref().unwrap().rows();
        rows.into_iter()
            .find(|row| row.key == key)
            .unwrap()
            .selected_label
    }

    #[test]
    fn options_open_the_settings_list() {
        let (_, mut rt) = open(metal_like());
        for key in [
            "settings-display",
            "settings-sound",
            "settings-overlay",
            "settings-controls",
            "settings-disc",
            "settings-appearance-auto",
            "settings-color-red",
            "settings-menu",
        ] {
            assert!(shown(&rt, key), "{key}");
        }
        // Appearance and colour are picked on the page itself and kept at once.
        use theme::{Accent, Appearance};
        click(&mut rt, "settings-appearance-light");
        assert_eq!(theme::appearance(), Appearance::Light);
        click(&mut rt, "settings-appearance-dark");
        assert!(theme::dark());
        click(&mut rt, "settings-color-red");
        assert_eq!((theme::dark(), theme::accent()), (true, Accent::Red));
        // The first key shows the focus where the click left it.
        for key in [Key::Left, Key::Left, Key::Enter] {
            press(&mut rt, key);
        }
        assert_eq!(theme::accent(), Accent::Blue);
        theme::choose(Appearance::Auto, Accent::Blue).unwrap();
        click(&mut rt, "settings-menu");
        assert!(!shown(&rt, "settings"));
        assert!(rt.state.settings.is_none());
    }

    /// The browser's settings (slice 6): WebGPU with 1 or 4 samples and no VSync control, no
    /// Disc or DSU pages, and Performance pacing on the Display page saved as `pacing`.
    #[test]
    fn the_web_offers_its_pages_only_and_saves_performance_pacing() {
        let web = Capabilities {
            upscaler: Upscaler::Own,
            gpu: Some(Gpu {
                max_texture_size: 8192,
                samples: vec![1, 4],
                anisotropy: true,
                surface: Surface::default(),
            }),
            software: Surface::default(),
        };
        let offered = Offered {
            dsu: false,
            disc: false,
            pacing: true,
            ..Offered::DESKTOP
        };
        let (files, mut rt) = open_with(web, offered, 0);
        for key in ["settings-display", "settings-sound", "settings-overlay"] {
            assert!(shown(&rt, key), "{key}");
        }
        assert!(!shown(&rt, "settings-controls") && !shown(&rt, "settings-disc"));
        click(&mut rt, "settings-display");
        let keys: Vec<_> = rt.state.settings.as_ref().unwrap().rows();
        let keys: Vec<_> = keys.iter().map(|row| row.key).collect();
        assert!(keys.contains(&"display_filter") && keys.contains(&"scale"));
        assert!(!keys.contains(&"vsync"));
        assert_eq!(value(&rt, "pacing"), "Off");
        rt.state.settings.as_mut().unwrap().cycle("pacing", true);
        assert_eq!(value(&rt, "pacing"), "On");
        let settings = rt.state.settings.as_mut().unwrap();
        settings.save(rt.state.menu.as_mut());
        assert_eq!(files.lock().unwrap().settings["pacing"], "spin");
        assert_eq!(value(&rt, "pacing"), "On");
    }

    #[test]
    fn display_page_shows_only_what_the_back_end_offers() {
        let mut limited = metal_like();
        let gpu = limited.gpu.as_mut().unwrap();
        gpu.anisotropy = false;
        gpu.samples = vec![1];
        let (_, mut rt) = open(limited);
        click(&mut rt, "settings-display");
        assert!(shown(&rt, "setting-renderer") && shown(&rt, "setting-scale"));
        assert!(!shown(&rt, "setting-msaa") && !shown(&rt, "setting-anisotropy"));
        // Sharpness shows only for Spatial.
        assert!(
            !rt.state
                .settings
                .as_ref()
                .unwrap()
                .rows()
                .iter()
                .any(|row| row.key == "sharpness")
        );

        let (_, mut rt) = open(Capabilities {
            upscaler: Upscaler::Fsr1,
            gpu: None,
            software: Surface {
                vsync_on: true,
                vsync_off: true,
            },
        });
        click(&mut rt, "settings-display");
        let keys: Vec<_> = rt
            .state
            .settings
            .as_ref()
            .unwrap()
            .rows()
            .iter()
            .map(|row| row.key)
            .collect();
        assert_eq!(
            keys,
            [
                "renderer",
                "display_fit",
                "display_filter",
                "display_widescreen",
                "vsync",
                "frame_pacing",
                "reduce_motion",
            ]
        );
        show_row(&mut rt, "reduce_motion");
        assert_eq!(value(&rt, "reduce_motion"), "Off");
        click(&mut rt, "setting-reduce_motion-next");
        assert_eq!(value(&rt, "reduce_motion"), "On");
        assert!(!crate::theme::reduced());
        click(&mut rt, "settings-save");
        assert!(crate::theme::reduced());
        crate::theme::save_reduced(false).unwrap();
    }

    /// Turns the pages of rows until `key`'s row shows.
    fn show_row(rt: &mut Runtime<State>, key: &str) {
        while !shown(rt, &format!("setting-{key}-next")) {
            click(rt, "settings-page-next");
        }
    }

    #[test]
    fn display_edits_save_to_what_the_cli_reads() {
        let (files, mut rt) = open(metal_like());
        click(&mut rt, "settings-display");
        assert!(!shown(&rt, "settings-save"), "nothing to save yet");
        show_row(&mut rt, "display_filter");
        // Sharp smooth → Sharp pixels → Smooth → Spatial.
        for _ in 0..3 {
            click(&mut rt, "setting-display_filter-next");
        }
        assert_eq!(value(&rt, "display_filter"), "FSR 1.0 upscaling");
        // Sharpness appears for Spatial; it may sit on the second page of rows.
        show_row(&mut rt, "sharpness");
        click(&mut rt, "setting-sharpness-next");
        assert_eq!(value(&rt, "sharpness"), "0.55");
        click(&mut rt, "settings-save");
        let saved = files.lock().unwrap().settings.clone();
        assert_eq!(saved["display_filter"], "spatial");
        assert_eq!(saved["sharpness"], 0.55);
        assert_eq!(files.lock().unwrap().display_saves, 1);
        // The page now reads the saved file: nothing pending, the same values.
        let settings = rt.state.settings.as_ref().unwrap();
        assert!(settings.edits.is_empty());
        let resolved = settings
            .data
            .as_ref()
            .unwrap()
            .display
            .resolve(&metal_like());
        assert_eq!(resolved["display_filter"].effective, "spatial");
        assert!(!shown(&rt, "settings-save"));
    }

    /// HOME's Display page over a running game names the upscaler that runs and says when the
    /// picture is too large for it, following the window and the resolution chosen.
    #[test]
    fn a_running_game_says_what_spatial_draws() {
        let (_, mut rt) = open(metal_like());
        click(&mut rt, "settings-display");
        let settings = rt.state.settings.as_mut().unwrap();
        settings
            .edits
            .insert("display_filter".into(), Some(json!("spatial")));
        let show = |settings: &mut Settings, upscaler, output| {
            settings.data.as_mut().unwrap().capabilities.upscaler = upscaler;
            settings.running = Some(RunningSettings {
                shown: Some(display::Shown {
                    picture: [640, 456],
                    output,
                }),
                ..Default::default()
            });
            let row = settings.quick_row("display_filter").unwrap();
            (row.selected_label, row.note.unwrap_or_default())
        };
        let metal = Upscaler::MetalFx { available: true };
        for (upscaler, name, instead) in [
            (metal, "MetalFX Spatial", "Sharp smooth is used instead"),
            (
                Upscaler::Fsr1,
                "FSR 1.0 upscaling",
                "Smooth is used instead",
            ),
            (Upscaler::Own, "Spatial upscaling", "Smooth is used instead"),
        ] {
            let (label, note) = show(settings, upscaler, [1440, 1080]);
            assert_eq!((label.as_str(), note.as_str()), (name, ""));
            let (label, note) = show(settings, upscaler, [600, 450]);
            assert_eq!(label, name);
            assert!(note.starts_with(instead), "{note}");
        }
        // 3× makes the picture larger than its place in this window.
        settings.edits.insert("scale".into(), Some(json!(3)));
        let (_, note) = show(settings, Upscaler::Fsr1, [1440, 1080]);
        assert!(note.starts_with("Smooth is used instead"), "{note}");
        settings.edits.insert("scale".into(), Some(json!(2)));
        assert_eq!(show(settings, Upscaler::Fsr1, [1440, 1080]).1, "");
        settings.edits.insert("scale".into(), Some(json!(3)));
        show_row(&mut rt, "display_filter");
        if let Some(dir) = crate::design::dir() {
            rt.invalidate();
            crate::design::capture(&mut rt, &dir, "spatial-instead");
        }
    }

    #[test]
    fn scale_steps_through_every_offered_factor_and_back_drops_edits() {
        let (files, mut rt) = open(metal_like());
        click(&mut rt, "settings-display");
        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.push(value(&rt, "scale"));
            click(&mut rt, "setting-scale-next");
        }
        assert_eq!(
            seen,
            [
                "Original (640×480)",
                "2× (1280×960)",
                "3× (1920×1440)",
                "4× (2560×1920)"
            ]
        );
        assert_eq!(value(&rt, "scale"), "Original (640×480)", "wraps around");
        click(&mut rt, "setting-scale-prev");
        assert_eq!(value(&rt, "scale"), "4× (2560×1920)");
        click(&mut rt, "settings-back");
        assert!(shown(&rt, "settings-display"));
        assert!(rt.state.settings.as_ref().unwrap().edits.is_empty());
        assert_eq!(files.lock().unwrap().display_saves, 0);
    }

    #[test]
    fn vsync_on_with_immediate_pacing_cannot_be_saved() {
        let (files, mut rt) = open(metal_like());
        click(&mut rt, "settings-display");
        // VSync and frame pacing are on the second page of rows.
        click(&mut rt, "settings-page-next");
        click(&mut rt, "setting-vsync-next"); // Default → On
        click(&mut rt, "setting-frame_pacing-prev"); // Default → Immediate
        assert_eq!(value(&rt, "vsync"), "On");
        assert_eq!(value(&rt, "frame_pacing"), "Immediate");
        assert!(shown(&rt, "settings-error"));
        click(&mut rt, "settings-save");
        assert_eq!(files.lock().unwrap().display_saves, 0);
    }

    #[test]
    fn sound_saves_volume_and_mute() {
        let (files, mut rt) = open(metal_like());
        click(&mut rt, "settings-sound");
        click(&mut rt, "setting-volume-prev");
        click(&mut rt, "setting-volume-prev");
        click(&mut rt, "setting-mute");
        click(&mut rt, "settings-save");
        let files = files.lock().unwrap();
        assert_eq!(
            files.sound,
            Sound {
                volume: 0.9,
                mute: true
            }
        );
        assert_eq!(files.sound_saves, 1);
    }

    #[test]
    fn overlay_page_saves_what_the_game_window_reads() {
        let (files, mut rt) = open(metal_like());
        assert!(!shown(&rt, "overlay-preview"));
        click(&mut rt, "settings-overlay");
        // The page shows the overlay as edited, in its corner, before it is saved.
        assert!(shown(&rt, "overlay-preview"));
        let left = rt.find("overlay").unwrap().0;
        click(&mut rt, "setting-overlay_shown-next");
        click(&mut rt, "setting-overlay_shortcut-next");
        click(&mut rt, "setting-overlay_corner-prev");
        let right = rt.find("overlay").unwrap().0;
        assert!(right > left);
        click(&mut rt, "setting-overlay_opacity-next");
        click(&mut rt, "setting-overlay_stat_fps-next");
        click(&mut rt, "settings-page-next");
        click(&mut rt, "setting-overlay_stat_audio-next");
        click(&mut rt, "settings-save");
        let saved = files.lock().unwrap().overlay.clone();
        assert_eq!(
            saved,
            Overlay {
                shown: true,
                shortcut: "f4".into(),
                corner: Corner::BottomRight,
                opacity: 70,
                stats: vec![Stat::Fields, Stat::Speed, Stat::Audio],
                ..Overlay::default()
            }
        );
        // Saved: nothing pending, so no Save button.
        assert!(!shown(&rt, "settings-save"));
    }

    fn typed(rt: &mut Runtime<State>, key: Key) {
        rt.key(KeyEvent {
            key,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn a_dsu_server_is_added_typed_routed_and_saved() {
        use crate::host::dsu::DsuTargetKind;
        let (files, mut rt) = open(metal_like());
        click(&mut rt, "settings-controls");
        click(&mut rt, "settings-controllers");
        click(&mut rt, "dsu-add");
        click(&mut rt, "dsu-host");
        for _ in 0.."127.0.0.1".len() {
            typed(&mut rt, Key::Backspace);
        }
        typed(&mut rt, Key::Text("10.0.0.5".into()));
        // Escape ends typing first; the page stays.
        typed(&mut rt, Key::Escape);
        assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::Server(0));
        click(&mut rt, "dsu-slot-0");
        click(&mut rt, "setting-dsu_enabled-next");
        click(&mut rt, "setting-dsu_kind-next");
        assert!(
            !shown(&rt, "setting-dsu_extension"),
            "a GameCube port has no extension"
        );
        typed(&mut rt, Key::Escape);
        assert!(shown(&rt, "dsu-slot-0"));
        click(&mut rt, "settings-save");
        let saved = files.lock().unwrap().dsu.clone();
        assert_eq!(saved.len(), 1);
        assert_eq!((saved[0].host.as_str(), saved[0].port), ("10.0.0.5", 26760));
        assert!(saved[0].slots[0].enabled);
        assert_eq!(saved[0].slots[0].target.kind, DsuTargetKind::GameCube);
        assert!(!saved[0].slots[1].enabled);
    }

    #[test]
    fn conflicting_dsu_slots_cannot_be_saved() {
        let (files, mut rt) = open(metal_like());
        click(&mut rt, "settings-controls");
        click(&mut rt, "settings-controllers");
        click(&mut rt, "dsu-add");
        for slot in 0..2 {
            click(&mut rt, &format!("dsu-slot-{slot}"));
            click(&mut rt, "setting-dsu_enabled-next");
            typed(&mut rt, Key::Escape);
        }
        // Slot 2 to Wii Remote 1 as well.
        click(&mut rt, "dsu-slot-1");
        click(&mut rt, "setting-dsu_player-prev");
        assert!(shown(&rt, "settings-error"));
        click(&mut rt, "settings-save");
        assert!(files.lock().unwrap().dsu.is_empty());
        // Up to the Controllers screen keeps the edits; leaving it drops them.
        typed(&mut rt, Key::Escape);
        typed(&mut rt, Key::Escape);
        typed(&mut rt, Key::Escape);
        let settings = rt.state.settings.as_ref().unwrap();
        assert_eq!((settings.page, settings.dsu.len()), (Page::Controls, 1));
        typed(&mut rt, Key::Escape);
        let settings = rt.state.settings.as_ref().unwrap();
        assert_eq!((settings.page, settings.dsu.len()), (Page::List, 0));
    }

    #[test]
    fn disc_page_offers_one_memory_choice() {
        let (files, mut rt) = open(metal_like());
        click(&mut rt, "settings-disc");
        assert_eq!(value(&rt, "game_memory"), "Auto");
        click(&mut rt, "setting-game_memory-next");
        click(&mut rt, "setting-game_memory-next");
        assert_eq!(value(&rt, "game_memory"), "256 MB");
        click(&mut rt, "settings-save");
        assert_eq!(
            files.lock().unwrap().disc,
            Disc {
                in_ram: false,
                cache_mib: Some(256),
                resume_off: false,
            }
        );
        // The last choice folds the whole-disc option in.
        for _ in 0..4 {
            click(&mut rt, "setting-game_memory-next");
        }
        assert_eq!(value(&rt, "game_memory"), "Whole disc");
        click(&mut rt, "settings-save");
        assert_eq!(
            files.lock().unwrap().disc,
            Disc {
                in_ram: true,
                cache_mib: None,
                resume_off: false,
            }
        );
        // Back to Auto stores neither entry.
        for _ in 0..6 {
            click(&mut rt, "setting-game_memory-prev");
        }
        assert_eq!(value(&rt, "game_memory"), "Auto");
        click(&mut rt, "settings-save");
        assert_eq!(files.lock().unwrap().disc, Disc::default());
    }

    #[test]
    fn escape_leaves_a_page_then_the_settings() {
        let (_, mut rt) = open(metal_like());
        click(&mut rt, "settings-sound");
        click(&mut rt, "setting-volume-next");
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
        let settings = rt.state.settings.as_ref().unwrap();
        assert_eq!(settings.page, Page::List);
        assert_eq!(settings.sound, Sound::default(), "unsaved volume dropped");
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.state.settings.is_none());
    }

    fn press(rt: &mut Runtime<State>, key: Key) {
        rt.key(KeyEvent {
            key,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
    }

    pub(crate) fn focused(rt: &Runtime<State>) -> Option<String> {
        rt.state.focus.focused()
    }

    #[test]
    fn arrow_keys_move_the_focus_step_values_and_enter_presses() {
        let (_, mut rt) = open(metal_like());
        assert!(!shown(&rt, "focus-ring"), "no ring before a key");
        press(&mut rt, Key::Down);
        assert_eq!(focused(&rt).as_deref(), Some("settings-display"));
        assert!(shown(&rt, "focus-ring"));
        press(&mut rt, Key::Right);
        assert_eq!(focused(&rt).as_deref(), Some("settings-sound"));
        press(&mut rt, Key::Left);
        // Controllers and Games folders make a second row of tiles.
        press(&mut rt, Key::Down);
        assert_eq!(focused(&rt).as_deref(), Some("settings-controls"));
        press(&mut rt, Key::Down);
        assert_eq!(focused(&rt).as_deref(), Some("settings-appearance-auto"));
        press(&mut rt, Key::Up);
        press(&mut rt, Key::Up);
        press(&mut rt, Key::Enter);
        assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::Display);
        // The page's first row takes the focus; left and right step its value.
        let first = focused(&rt).expect("a row has the focus");
        let row = first.strip_prefix("setting-").expect("a row value");
        let before = value(&rt, row);
        press(&mut rt, Key::Right);
        assert_ne!(value(&rt, row), before);
        press(&mut rt, Key::Left);
        assert_eq!(value(&rt, row), before);
        press(&mut rt, Key::Down);
        assert_ne!(focused(&rt), Some(first));
        // A click still works with the ring drawn, and Escape goes up, then out.
        click(&mut rt, "settings-back");
        assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::List);
        press(&mut rt, Key::Escape);
        assert!(rt.state.settings.is_none());
    }

    #[test]
    fn the_sound_page_steps_volume_from_the_keys() {
        let (_, mut rt) = open(metal_like());
        click(&mut rt, "settings-sound");
        press(&mut rt, Key::Down);
        assert_eq!(focused(&rt).as_deref(), Some("setting-volume"));
        press(&mut rt, Key::Left);
        assert!(rt.state.settings.as_ref().unwrap().sound.volume < Sound::default().volume);
        press(&mut rt, Key::Down);
        assert_eq!(focused(&rt).as_deref(), Some("setting-mute"));
        press(&mut rt, Key::Enter);
        assert!(rt.state.settings.as_ref().unwrap().sound.mute);
    }

    #[test]
    fn a_gamepad_reaches_options_from_the_home_menu_and_b_backs_out() {
        let (files, mut rt) = open(metal_like());
        press(&mut rt, Key::Escape);
        assert!(rt.state.settings.is_none());
        let pad = |rt: &mut Runtime<State>, step: Navigate| {
            files.lock().unwrap().pad_steps.push(step);
            rt.frame(1.0 / 60.0);
        };
        // The focus stays where the last click left it.
        pad(&mut rt, Navigate::Down);
        assert_eq!(focused(&rt).as_deref(), Some("options"));
        pad(&mut rt, Navigate::Up);
        assert_eq!(focused(&rt).as_deref(), Some("slot0"), "the add-game tile");
        for _ in 0..4 {
            if matches!(
                focused(&rt).as_deref(),
                Some("options" | "mail" | "folders")
            ) {
                break;
            }
            pad(&mut rt, Navigate::Down);
        }
        for _ in 0..3 {
            if focused(&rt).as_deref() == Some("options") {
                break;
            }
            pad(&mut rt, Navigate::Left);
        }
        assert_eq!(focused(&rt).as_deref(), Some("options"));
        pad(&mut rt, Navigate::Select);
        assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::List);
        pad(&mut rt, Navigate::Select);
        assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::Display);
        pad(&mut rt, Navigate::Back);
        assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::List);
        pad(&mut rt, Navigate::Back);
        assert!(rt.state.settings.is_none());
    }

    #[test]
    fn right_past_a_rows_last_tile_turns_the_page() {
        let (_, mut rt) = open_with(metal_like(), Offered::DESKTOP, 13);
        press(&mut rt, Key::Escape);
        press(&mut rt, Key::Down);
        assert_eq!(focused(&rt).as_deref(), Some("options"));
        press(&mut rt, Key::Up);
        assert_eq!(focused(&rt).as_deref(), Some("slot8"));
        for _ in 0..3 {
            press(&mut rt, Key::Right);
        }
        assert_eq!(focused(&rt).as_deref(), Some("slot11"));
        press(&mut rt, Key::Right);
        assert_eq!(rt.state.page(), 1);
        // Row three of page two is empty: the focus falls back to the page's first tile.
        assert_eq!(focused(&rt).as_deref(), Some("slot12"));
        press(&mut rt, Key::Left);
        assert_eq!(rt.state.page(), 0);
        assert_eq!(focused(&rt).as_deref(), Some("slot3"));
    }

    /// The controller pages: a key row takes the next key, a pad row steps its input, the
    /// Remotes and order rows step, and Save writes only what differs from the defaults.
    #[test]
    fn controls_bind_keys_and_pads_and_save() {
        let (files, mut rt) = open(metal_like());
        assert!(!shown(&rt, "controls-remotes"));
        files.lock().unwrap().controls = Some(Controls::default());
        click(&mut rt, "settings-menu");
        click(&mut rt, "options");
        click(&mut rt, "settings-controls");
        assert!(shown(&rt, "settings-controllers"), "the DSU servers stay");
        click(&mut rt, "controls-keys");
        click(&mut rt, "setting-a");
        assert_eq!(value(&rt, "a"), "Press a key…");
        typed(&mut rt, Key::Text("Q".into()));
        assert_eq!(value(&rt, "a"), "Q");
        // Escape while waiting cancels the wait only.
        click(&mut rt, "setting-b");
        typed(&mut rt, Key::Escape);
        assert_eq!(
            (
                rt.state.settings.as_ref().unwrap().page,
                value(&rt, "b").as_str()
            ),
            (Page::Keys, "X")
        );
        click(&mut rt, "settings-save");
        typed(&mut rt, Key::Escape);
        click(&mut rt, "controls-pad");
        click(&mut rt, "setting-a-next");
        assert_eq!(value(&rt, "a"), "B (east)");
        click(&mut rt, "settings-save");
        typed(&mut rt, Key::Escape);
        click(&mut rt, "controls-remotes");
        click(&mut rt, "setting-real_remotes-next");
        click(&mut rt, "settings-save");
        typed(&mut rt, Key::Escape);
        // Remote 2's card: its picker lists the DualSense after Auto, Off and the keyboard.
        click(&mut rt, "port-remote-2");
        click(&mut rt, "port-source-3");
        click(&mut rt, "settings-save");
        let mut written = serde_json::Map::new();
        files
            .lock()
            .unwrap()
            .controls
            .as_ref()
            .unwrap()
            .write(&mut written);
        assert_eq!(
            Value::Object(written),
            json!({
                "keyboard": {"a": "q"},
                "controller": {"a": "b"},
                "real_remotes": true,
                "controller_ports": {
                    "remote": ["auto", {"gamepad": "DualSense Wireless Controller"}, "auto", "auto"],
                    "gamecube": ["auto", "auto", "auto", "auto"],
                },
            })
        );
    }

    /// Spec 06d §5: eight cards, a picker per card, and picking a DSU slot aims its row.
    /// The owner's mix: Remote 1 on the DualSense, Remote 2 on DSU, the server built in.
    #[test]
    fn controllers_screen_assigns_any_source_to_any_port() {
        let (files, mut rt) = open(metal_like());
        files.lock().unwrap().controls = Some(Controls::default());
        click(&mut rt, "settings-menu");
        click(&mut rt, "options");
        click(&mut rt, "settings-controls");
        for n in 1..=4 {
            assert!(shown(&rt, &format!("port-remote-{n}")), "Remote {n}");
            assert!(shown(&rt, &format!("port-gamecube-{n}")), "GameCube {n}");
        }
        let settings = rt.state.settings.as_ref().unwrap();
        let resolved = port_view::resolve(&settings.controls, &settings.sources, &[], &[]);
        let card = port_view::card(
            Port::remote(0),
            &settings.controls,
            &settings.sources,
            &[],
            &[],
            &resolved,
        );
        assert_eq!(card.source, "Auto · DualSense");

        click(&mut rt, "settings-controllers");
        click(&mut rt, "dsu-add");
        typed(&mut rt, Key::Escape);
        typed(&mut rt, Key::Escape);
        assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::Controls);

        click(&mut rt, "port-remote-1");
        click(&mut rt, "port-source-3");
        click(&mut rt, "port-remote-2");
        let choices = port_view::choices(
            Port::remote(1),
            &rt.state.settings.as_ref().unwrap().controls,
            &rt.state.settings.as_ref().unwrap().sources,
            &rt.state.settings.as_ref().unwrap().dsu,
            &[],
        );
        let dsu = choices
            .iter()
            .position(|choice| choice.source == Source::Dsu { server: 0, slot: 0 })
            .unwrap();
        // The picker pages: the DSU slot may be on the second page.
        while !shown(&rt, &format!("port-source-{dsu}")) {
            click(&mut rt, "port-page-next");
        }
        click(&mut rt, &format!("port-source-{dsu}"));
        assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::Controls);
        // Remote 2's extension goes to its DSU row.
        click(&mut rt, "port-remote-2");
        click(&mut rt, "port-extension");
        typed(&mut rt, Key::Escape);
        click(&mut rt, "settings-save");

        let files = files.lock().unwrap();
        let controls = files.controls.as_ref().unwrap();
        assert_eq!(
            controls.ports.remote[0],
            Source::Gamepad {
                name: "DualSense Wireless Controller".into(),
                nth: 0
            }
        );
        assert_eq!(controls.ports.remote[1], Source::Dsu { server: 0, slot: 0 });
        let row = &files.dsu[0].slots[0];
        assert!(row.enabled);
        assert_eq!(
            (row.target.kind, row.target.player, row.extension),
            (
                crate::host::dsu::DsuTargetKind::WiiRemote,
                2,
                crate::host::dsu::DsuExtension::Nunchuk
            )
        );
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn motion_plus_can_be_discarded_or_saved_on_one_remote_before_a_phone_connects() {
        let (files, mut rt) = open(metal_like());
        files.lock().unwrap().controls = Some(Controls::default());
        click(&mut rt, "settings-menu");
        click(&mut rt, "options");
        click(&mut rt, "settings-controls");
        click(&mut rt, "port-gamecube-1");
        assert!(!shown(&rt, "port-motion-plus"));
        click(&mut rt, "settings-back");
        click(&mut rt, "port-remote-3");
        assert!(shown(&rt, "port-extension"));
        assert!(shown(&rt, "port-motion-plus"));
        click(&mut rt, "port-motion-plus");
        click(&mut rt, "settings-back");
        assert!(controls_page_pending(
            rt.state.settings.as_ref().unwrap(),
            Port::remote(2)
        ));
        click(&mut rt, "settings-back");
        click(&mut rt, "settings-controls");
        assert_eq!(
            rt.state
                .settings
                .as_ref()
                .unwrap()
                .controls
                .ports
                .motion_plus,
            [false; 4]
        );
        click(&mut rt, "port-remote-3");
        // The value controls are under the right-hand column of sources.
        press(&mut rt, Key::Down);
        press(&mut rt, Key::Right);
        for _ in 0..4 {
            press(&mut rt, Key::Down);
        }
        assert_eq!(focused(&rt).as_deref(), Some("port-extension"));
        press(&mut rt, Key::Down);
        assert_eq!(focused(&rt).as_deref(), Some("port-motion-plus"));
        press(&mut rt, Key::Right);
        assert!(shown(&rt, "settings-save"));
        click(&mut rt, "settings-save");
        let mut expected = Controls::default();
        expected.ports.motion_plus[2] = true;
        assert_eq!(files.lock().unwrap().controls.as_ref(), Some(&expected));
        click(&mut rt, "settings-back");
        click(&mut rt, "settings-back");
        click(&mut rt, "settings-menu");
        click(&mut rt, "options");
        click(&mut rt, "settings-controls");
        let settings = rt.state.settings.as_ref().unwrap();
        assert_eq!(settings.controls, expected);
        assert!(!controls_page_pending(settings, Port::remote(2)));
        click(&mut rt, "port-remote-3");
        click(&mut rt, "port-motion-plus-prev");
        click(&mut rt, "settings-save");
        assert_eq!(
            files.lock().unwrap().controls.as_ref(),
            Some(&Controls::default())
        );
    }

    /// The cards and pickers work from the arrow keys (and so a gamepad or Remote's D-pad).
    #[test]
    fn port_cards_navigate_from_the_keys() {
        let (files, mut rt) = open(metal_like());
        files.lock().unwrap().controls = Some(Controls::default());
        click(&mut rt, "settings-menu");
        click(&mut rt, "options");
        click(&mut rt, "settings-controls");
        press(&mut rt, Key::Down);
        let first = focused(&rt).expect("a card has the focus");
        assert!(first.starts_with("port-remote-"), "{first}");
        press(&mut rt, Key::Down);
        assert!(focused(&rt).unwrap().starts_with("port-gamecube-"));
        press(&mut rt, Key::Enter);
        assert!(matches!(
            rt.state.settings.as_ref().unwrap().page,
            Page::Port(Port {
                kind: PortKind::GameCube,
                ..
            })
        ));
        press(&mut rt, Key::Down);
        assert!(focused(&rt).unwrap().starts_with("port-source-"));
        press(&mut rt, Key::Escape);
        assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::Controls);
    }

    /// What a frame of a still page costs, resting and redrawn, and how many of them a page draws by itself in ten
    /// seconds. Run it with `--ignored still_pages` and nothing else going on.
    #[cfg(unix)]
    #[test]
    #[ignore = "a measurement"]
    fn still_pages_cost() {
        let spent = || {
            let mut time = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: `time` outlives the call.
            unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
            time.tv_sec as f64 * 1e3 + time.tv_nsec as f64 / 1e6
        };
        let median = |mut times: Vec<f64>| {
            times.sort_by(f64::total_cmp);
            times.get(times.len() / 2).copied().unwrap_or(f64::NAN)
        };
        for page in ["home", "game"] {
            let shelf = || {
                Box::new(Fake {
                    files: Arc::new(Mutex::new(Files {
                        settings: json!({}),
                        games: 11,
                        ..Files::default()
                    })),
                    capabilities: metal_like(),
                    offered: Offered::DESKTOP,
                })
            };
            let open = move |s: &mut State| {
                if page == "game" {
                    s.open_game(1);
                }
            };
            let (app, _) = crate::menu::app(shelf());
            let mut rt = app.headless_runtime((1280., 800.), Env::new(false, 2.));
            rt.frame(0.);
            rt.update(move |s, _| open(s));
            for _ in 0..600 {
                rt.frame(1. / 60.);
            }
            let drawn = (0..600).filter(|_| rt.frame(1. / 60.)).count();
            let (app, _) = crate::menu::app(shelf());
            let config = rune::tooling::headless::HeadlessStepperConfig::default()
                .size(1280., 800.)
                .scale(2.)
                .dark(false)
                .run_on_ready(true);
            let mut menu = app.headless_stepper(config).unwrap();
            menu.step_frames(10).unwrap();
            menu.update(move |s, _| open(s));
            menu.step_frames(240).unwrap();
            eprintln!("{page}: {drawn} frames drawn in 10 s at rest");
            for redrawn in [false, true] {
                let (mut cpu, mut gpu) = (Vec::new(), Vec::new());
                for _ in 0..300 {
                    let before = spent();
                    if redrawn {
                        menu.update(|_, _| ());
                    }
                    let times = menu.step_frame().unwrap();
                    cpu.push(spent() - before);
                    gpu.extend(times.gpu_ms);
                }
                let what = if redrawn { "redrawn" } else { "still" };
                eprintln!(
                    "{page}, {what}: a frame takes {:.3} ms, on the GPU {:.3} ms",
                    median(cpu),
                    median(gpu)
                );
            }
        }
    }

    #[test]
    fn a_game_page_opens_on_start_and_a_step_down_reaches_start_fresh() {
        let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 2);
        press(&mut rt, Key::Escape);
        files.lock().unwrap().full = true;
        rt.update(|s, _| s.open_game(1));
        crate::design::settle(&mut rt);
        press(&mut rt, Key::Down);
        assert_eq!(focused(&rt).as_deref(), Some("menu-start"));
        press(&mut rt, Key::Left);
        assert_eq!(focused(&rt).as_deref(), Some("menu-menu"));
        for (_, w, h) in crate::design::SHAPES {
            for records in [None, Some(Ok(()))] {
                files.lock().unwrap().records = records;
                rt.set_viewport((w, h), 1.);
                rt.invalidate();
                crate::design::settle(&mut rt);
                rt.state.focus.put(Some("menu-start"));
                press(&mut rt, Key::Down);
                assert_eq!(focused(&rt).as_deref(), Some("menu-start-fresh"));
            }
        }
        // Back answers the question first, then leaves the page.
        rt.click("menu-remove");
        crate::design::settle(&mut rt);
        assert!(shown(&rt, "menu-keep"));
        press(&mut rt, Key::Escape);
        crate::design::settle(&mut rt);
        assert!(!shown(&rt, "menu-keep") && shown(&rt, "menu-start"));
        press(&mut rt, Key::Escape);
        crate::design::settle(&mut rt);
        assert!(!shown(&rt, "menu-start"));
    }

    /// Every small button of a page with an earlier place, by D-pad alone.
    #[test]
    fn the_buttons_of_a_page_with_an_earlier_place_are_all_reached() {
        let dir = crate::design::dir();
        let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 40);
        press(&mut rt, Key::Escape);
        files.lock().unwrap().full = true;
        for (shape, w, h) in crate::design::SHAPES {
            for records in [None, Some(Ok(()))] {
                let recorded = records.is_some();
                files.lock().unwrap().records = records;
                rt.set_viewport((w, h), 1.);
                rt.update(|s, _| s.open_game(5));
                crate::design::settle(&mut rt);
                crate::design::buttons_fit(&rt, w, h, &format!("an earlier place at {shape}"));
                rt.pointer_leave();
                // The first press only shows where the focus is.
                press(&mut rt, Key::Down);
                let mut from = |key: &str, step| {
                    rt.state.focus.put(Some(key));
                    press(&mut rt, step);
                    focused(&rt).unwrap()
                };
                assert_eq!(from("menu-start", Key::Down), "menu-start-fresh", "{shape}");
                // Every button that steps lead to, from Start on.
                let mut reached = vec!["menu-start".to_owned()];
                let mut next = 0;
                while let Some(key) = reached.get(next).cloned() {
                    next += 1;
                    for step in [Key::Left, Key::Right, Key::Up, Key::Down] {
                        let to = from(&key, step);
                        if !reached.contains(&to) {
                            reached.push(to);
                        }
                    }
                }
                assert_eq!(
                    reached.len(),
                    6 + usize::from(recorded),
                    "{reached:?} at {shape}"
                );
                if let Some(dir) = &dir {
                    for (theme, appearance) in [
                        ("light", crate::theme::Appearance::Light),
                        ("dark", crate::theme::Appearance::Dark),
                    ] {
                        crate::theme::choose(appearance, crate::theme::Accent::Blue).unwrap();
                        rt.state.focus.put(Some("menu-earlier-place"));
                        rt.invalidate();
                        let record = if recorded { "-record" } else { "" };
                        crate::design::capture(
                            &mut rt,
                            dir,
                            &format!("earlier-{shape}{record}-{theme}"),
                        );
                    }
                }
                press(&mut rt, Key::Escape);
                crate::design::settle(&mut rt);
            }
        }
    }

    /// A phone's pointer and D-pad on both rows of a game's buttons.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_phone_reaches_both_rows_of_a_game_page() {
        let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 2);
        press(&mut rt, Key::Escape);
        {
            let mut files = files.lock().unwrap();
            files.full = true;
            files.records = Some(Ok(()));
        }
        let play = |rt: &mut Runtime<State>| {
            for _ in 0..4 {
                rt.frame(1. / 60.);
            }
            focused(rt)
        };
        for (shape, w, h) in crate::design::SHAPES {
            rt.set_viewport((w, h), 1.);
            rt.update(|s, _| s.open_game(1));
            crate::design::settle(&mut rt);
            let point = |rt: &mut Runtime<State>, key: &str| {
                let [x, y, width, height] = rt.state.focus.rect(key).unwrap();
                let at = [(x + width / 2.) / w, (y + height / 2.) / h];
                // From beside the window, so that it leads at once.
                for at in [None, Some(at)] {
                    files.lock().unwrap().phone_point = Some(at);
                    play(rt);
                }
                focused(rt)
            };
            for key in [
                "menu-start",
                "menu-menu",
                "menu-remove",
                "menu-rebuild",
                "menu-record",
                "menu-start-fresh",
                "menu-start",
            ] {
                assert_eq!(point(&mut rt, key).as_deref(), Some(key), "{shape}");
            }
            let steps = [
                (Navigate::Down, "menu-start-fresh"),
                (Navigate::Left, "menu-rebuild"),
                (Navigate::Right, "menu-start-fresh"),
                (Navigate::Up, "menu-start"),
                (Navigate::Left, "menu-menu"),
                (Navigate::Right, "menu-start"),
                (Navigate::Down, "menu-start-fresh"),
            ];
            for (step, key) in steps {
                files.lock().unwrap().pad_steps.push(step);
                assert_eq!(play(&mut rt).as_deref(), Some(key), "{step:?} at {shape}");
            }
            files.lock().unwrap().pad_steps.push(Navigate::Back);
            play(&mut rt);
        }
    }

    #[test]
    fn a_games_folder_is_added_and_removed_after_a_question() {
        let (files, mut rt) = open(metal_like());
        click(&mut rt, "settings-folders");
        crate::design::settle(&mut rt);
        assert!(shown(&rt, "menu-add-folder"));
        for name in ["One", "Two"] {
            rt.update(move |s, _| s.add_folder(format!("/Games/{name}").into()));
        }
        crate::design::settle(&mut rt);
        rt.click("folder-remove-0");
        crate::design::settle(&mut rt);
        rt.click("folder-keep");
        crate::design::settle(&mut rt);
        assert_eq!(files.lock().unwrap().folders.len(), 2);
        rt.click("folder-remove-0");
        crate::design::settle(&mut rt);
        rt.click("folder-remove-now");
        crate::design::settle(&mut rt);
        assert_eq!(files.lock().unwrap().folders, ["/Games/Two"]);
        assert!(shown(&rt, "folder-remove-0") && !shown(&rt, "folder-remove-1"));
    }

    #[test]
    fn a_game_starts_fresh_or_recorded_from_its_page() {
        let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 2);
        press(&mut rt, Key::Escape);
        press(&mut rt, Key::Escape);
        rt.update(|s, _| s.open_game(1));
        crate::design::settle(&mut rt);
        assert!(!crate::page::tests::shown(&rt, "menu-record"));
        rt.click("menu-start-fresh");
        crate::design::settle(&mut rt);
        assert_eq!(files.lock().unwrap().played, ["fresh:game1"]);

        // A build too old to record says so and stays on the page.
        files.lock().unwrap().records = Some(Err("Rebuild it.".into()));
        rt.update(|s, _| s.open_game(1));
        crate::design::settle(&mut rt);
        rt.click("menu-record");
        crate::design::settle(&mut rt);
        assert_eq!(files.lock().unwrap().played.len(), 1);
        assert!(crate::page::tests::shown(&rt, "menu-record"));
        files.lock().unwrap().records = Some(Ok(()));
        rt.click("menu-record");
        crate::design::settle(&mut rt);
        assert_eq!(files.lock().unwrap().played[1..], ["record:game1"]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn capture_motion(dir: &std::path::Path) {
        use crate::menu::GameWindow;
        let files = Arc::new(Mutex::new(Files {
            games: 16,
            banners: std::env::var_os("ALCHEMII_BANNERS").map(Into::into),
            settings: json!({}),
            ..Files::default()
        }));
        let (app, _) = crate::menu::app(Box::new(Fake {
            files: files.clone(),
            capabilities: metal_like(),
            offered: Offered::DESKTOP,
        }));
        let mut rt = app.headless_runtime((800., 500.), Env::new(false, 1.));
        rt.frame(0.);
        crate::design::settle(&mut rt);
        let film = |rt: &mut Runtime<State>, name: &str| crate::design::sequence(rt, dir, name);
        let (x, y) = rt.find("slot1").unwrap();
        rt.pointer_move(x, y);
        film(&mut rt, "hover");
        rt.pointer_leave();
        press(&mut rt, Key::Down);
        press(&mut rt, Key::Right);
        film(&mut rt, "focus");
        files.lock().unwrap().pad_steps.push(Navigate::Menu);
        film(&mut rt, "preview");
        press(&mut rt, Key::Escape);
        film(&mut rt, "back");
        let (x, y) = rt.find("next-page").unwrap();
        rt.pointer_move(x, y);
        film(&mut rt, "arrow");
        rt.click("next-page");
        film(&mut rt, "page");
        rt.click("previous-page");
        film(&mut rt, "reverse");
        let (x, y) = rt.find("options").unwrap();
        rt.pointer_move(x, y);
        film(&mut rt, "dock");
        rt.pointer_down(x, y);
        film(&mut rt, "press");
        rt.pointer_up(x, y);
        film(&mut rt, "options");
        rt.click("settings-display");
        film(&mut rt, "display");
        let (x, y) = rt.find("setting-display_filter").unwrap();
        rt.pointer_move(x, y);
        film(&mut rt, "row");
        rt.click("setting-display_filter-next");
        film(&mut rt, "value");
        press(&mut rt, Key::Escape);
        press(&mut rt, Key::Escape);
        crate::design::settle(&mut rt);
        rt.click("slot1");
        files.lock().unwrap().game_window = GameWindow::Booting;
        film(&mut rt, "start");
        files.lock().unwrap().game_window = GameWindow::Presented;
        rt.frame(1. / 60.);
        files.lock().unwrap().game_window = GameWindow::Returning(None);
        rt.frame(1. / 60.);
        files.lock().unwrap().game_window = GameWindow::Idle;
        film(&mut rt, "return");
        rt.update(|s, tx| {
            tx.animated();
            s.design_build(Some(0.28))
        });
        film(&mut rt, "building");
        rt.update(|s, tx| {
            tx.animated();
            s.design_build(Some(0.93))
        });
        film(&mut rt, "progress");
        rt.update(|s, tx| {
            tx.animated();
            s.design_build(None)
        });
        film(&mut rt, "ready");
        #[cfg(target_os = "macos")]
        {
            use rune::WindowEvent;
            let moved = |x| WindowEvent::PointerMoved {
                x,
                y: 122.,
                physical_x: x as f64,
                physical_y: 122.,
                mods: Default::default(),
            };
            rt.update(|s, tx| {
                s.hand.event(&moved(182.), tx);
            });
            crate::design::settle(&mut rt);
            rt.update(|s, tx| {
                s.hand.event(&moved(294.), tx);
            });
            film(&mut rt, "hand");
            rt.update(|s, tx| {
                s.hand.event(
                    &WindowEvent::PointerButton {
                        button: rune::PointerButton::Primary,
                        pressed: true,
                        position: Some((294., 122.)),
                        mods: Default::default(),
                    },
                    tx,
                );
            });
            film(&mut rt, "squash");
            rt.update(|s, tx| s.hand.leave(tx));
        }
        crate::theme::save_reduced(true).unwrap();
        rt.click("next-page");
        film(&mut rt, "reduced");
        crate::theme::save_reduced(false).unwrap();
    }

    /// Design captures of the home menu and every settings page (see `design.rs`).
    #[test]
    #[ignore]
    fn design_menu() {
        let Some(dir) = crate::design::dir() else {
            return;
        };
        if std::env::var_os("ALCHEMII_MOTION").is_some() {
            capture_motion(&dir);
            return;
        }
        let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 7);
        files.lock().unwrap().dsu = vec![DsuServerConfig::default()];
        files.lock().unwrap().controls = Some(Controls::default());
        click(&mut rt, "settings-menu");
        click(&mut rt, "options");
        let shot = |rt: &mut Runtime<State>, name: &str| crate::design::capture(rt, &dir, name);
        shot(&mut rt, "options");
        for (theme, look) in crate::design::LOOKS {
            theme::choose(look.0, look.1).unwrap();
            rt.invalidate();
            shot(&mut rt, &format!("{theme}-options"));
            click(&mut rt, "settings-display");
            shot(&mut rt, &format!("{theme}-display"));
            click(&mut rt, "settings-back");
            click(&mut rt, "settings-menu");
            shot(&mut rt, &format!("{theme}-home"));
            click(&mut rt, "options");
        }
        theme::choose(Default::default(), Default::default()).unwrap();
        rt.invalidate();
        for (key, name) in [
            ("settings-display", "options-display"),
            ("settings-sound", "options-sound"),
            ("settings-overlay", "options-overlay"),
            ("settings-disc", "options-disc"),
        ] {
            click(&mut rt, key);
            shot(&mut rt, name);
            click(&mut rt, "settings-back");
        }
        click(&mut rt, "settings-controls");
        click(&mut rt, "settings-controllers");
        click(&mut rt, "dsu-add");
        shot(&mut rt, "options-dsu-server");
        click(&mut rt, "dsu-slot-0");
        shot(&mut rt, "options-dsu-slot");
        click(&mut rt, "settings-back");
        click(&mut rt, "settings-back");
        shot(&mut rt, "options-dsu");
        click(&mut rt, "settings-back");
        shot(&mut rt, "options-controls");
        click(&mut rt, "port-remote-2");
        shot(&mut rt, "options-port");
        click(&mut rt, "port-source-3");
        shot(&mut rt, "options-controls-picked");
        for (key, name) in [
            ("controls-remotes", "options-remotes"),
            ("controls-pad", "options-pad"),
            ("controls-keys", "options-keys"),
        ] {
            click(&mut rt, key);
            if key == "controls-keys" {
                click(&mut rt, "setting-b");
            }
            shot(&mut rt, name);
            if key == "controls-keys" {
                press(&mut rt, Key::Escape);
            }
            press(&mut rt, Key::Escape);
        }
        press(&mut rt, Key::Escape);
        press(&mut rt, Key::Escape);
        shot(&mut rt, "home");
        #[cfg(target_os = "macos")]
        {
            use rune::WindowEvent;
            let moved = WindowEvent::PointerMoved {
                x: 635.,
                y: 355.,
                physical_x: 1270.,
                physical_y: 710.,
                mods: Default::default(),
            };
            let event = |rt: &mut Runtime<State>, e: &WindowEvent| {
                rt.update(|s, tx| {
                    s.hand.event(e, tx);
                });
                rt.frame(1. / 60.);
            };
            rt.pointer_move(635., 355.);
            event(&mut rt, &moved);
            shot(&mut rt, "cursor-inside");
            event(&mut rt, &WindowEvent::Focused(false));
            event(&mut rt, &moved);
            shot(&mut rt, "cursor-inactive");
            assert_eq!(rt.cursor(), rune::Cursor::Default);
            event(&mut rt, &WindowEvent::Focused(true));
            event(&mut rt, &moved);
            event(
                &mut rt,
                &WindowEvent::PointerLeft {
                    mods: Default::default(),
                },
            );
            rt.pointer_leave();
            shot(&mut rt, "cursor-exit");
            assert_eq!(rt.cursor(), rune::Cursor::Default);
        }
        press(&mut rt, Key::Down);
        press(&mut rt, Key::Up);
        press(&mut rt, Key::Up);
        press(&mut rt, Key::Right);
        shot(&mut rt, "home-focus");
        files.lock().unwrap().pad_steps.push(Navigate::Menu);
        rt.frame(1.0 / 60.0);
        shot(&mut rt, "tile-preview");
        press(&mut rt, Key::Escape);
        click(&mut rt, "mail");
        shot(&mut rt, "messages");
        press(&mut rt, Key::Escape);
        click(&mut rt, "options");
        click(&mut rt, "settings-folders");
        shot(&mut rt, "folders");
        for (kind, name) in [
            (crate::panels::Kind::Dsu(0, 0), "tools-dsu"),
            (crate::panels::Kind::Log, "tools-log"),
        ] {
            rt.state.open_panel(kind);
            rt.invalidate();
            shot(&mut rt, name);
            press(&mut rt, Key::Escape);
        }

        let (_, mut empty) = open(metal_like());
        click(&mut empty, "settings-menu");
        shot(&mut empty, "home-empty");
        let (_, mut paged) = open_with(metal_like(), Offered::DESKTOP, 13);
        click(&mut paged, "settings-menu");
        shot(&mut paged, "home-paged");
    }
}
