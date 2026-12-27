//! The HOME screen over the paused, dimmed game (docs/rune-gui-rust.md, slice 4): the
//! game's name, the clock and Close along the top, Wii Menu and Reset in the middle over the
//! smaller tiles and the quick controls, and one card per connected player along the bottom.
//! This file holds what it does, `view` how it looks. Pointer, keys and gamepads (through the
//! session's `Navigate` events) all drive it through the shared [`crate::focus`]. The desktop game window and the browser's overlay canvas
//! both draw it through [`Shell`].

use crate::cue::{self, Cue};
use crate::glyph::Glyph;
use crate::host::{HostCommand, Navigate, PointerAction};
use crate::panels::{self, Content, Kind, Panel};
use crate::settings::{self, Host, Settings, Store};
use alchemii_gui::calibration::CalibrationAction;
use rune::{El, Pixels, Tx};

mod view;
pub(crate) use view::view;

/// Save and load slots shown on the save page.
const SLOTS: u8 = 3;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) enum Page {
    #[default]
    Main,
    Controller,
    Save,
}

/// The HOME screen's state while it is open.
#[derive(Default)]
pub(crate) struct HomeScreen {
    pub page: Page,
    /// A short USB discovery interval during which HOME remains interactive.
    pub sync_until: Option<std::time::Instant>,
    /// The settings as the game runs with them, for the quick controls and the player cards.
    pub quick: Option<Settings>,
    /// When [`tick`] last looked at the controllers and the clock.
    ticked: Option<rune::time::Instant>,
    /// The settings page HOME opened: leaving it comes back here.
    opened: Option<settings::Page>,
    /// The pictures of the save slots, where a state has one.
    pub pictures: Vec<Option<Pixels>>,
    /// The states they belong to, and how many pictures had been written by then.
    pictured: Option<(Vec<Option<u64>>, u64)>,
    /// The controller page offers the pointer actions.
    pub pointer: bool,
    pub tools: Vec<Kind>,
    pub panel: Option<Panel>,
    pub reset_pointer: bool,
    pub clear_auto: bool,
    /// What waits for a yes.
    asking: Option<Action>,
    /// The pointer can be calibrated, and automatically ([`Shell::calibration`]).
    pub calibration: (bool, bool),
    /// The controller settings pages the controller page opens ([`Shell::controller_pages`]).
    pub pages: Vec<(&'static str, &'static str, settings::Page)>,
}

/// The window under the HOME screen: the desktop game window or the browser overlay. As a
/// settings [`Host`] it shows the home menu's own Controllers pages over the paused game.
pub(crate) trait Shell: Host {
    fn home(&self) -> Option<&HomeScreen>;
    fn home_mut(&mut self) -> Option<&mut HomeScreen>;
    /// Opens or closes the HOME screen, pausing or resuming the game.
    fn toggle_home(&mut self);
    fn command(&mut self, command: HostCommand);
    fn return_to_menu(&mut self) {
        self.command(HostCommand::Menu);
        self.toggle_home();
    }
    /// This is the Wii Menu as the player's main screen: leaving it goes to Alchemii's own.
    fn main_screen(&self) -> bool {
        false
    }
    /// Where the window is dragged by its title bar, under the controls.
    fn title_band(&self, _w: f32) -> Option<El> {
        None
    }
    /// The menu in the title bar.
    fn title_menu(&self, _w: f32, _h: f32, _aside: Option<[f32; 2]>) -> Option<El> {
        None
    }
    /// How wide that menu's button is.
    fn title_menu_width(&self) -> f32 {
        0.
    }
    /// That menu is open and took the step.
    fn title_step(&mut self, _: Navigate, _: &mut Tx) -> bool {
        false
    }
    /// The core can save and load state slots.
    fn save_states(&self) -> bool;
    fn usb_sync_available(&self) -> bool {
        false
    }
    fn press_sync(&mut self) {}
    /// The session records its play.
    fn recording(&self) -> bool {
        false
    }
    /// When each state slot was saved (Unix milliseconds), none for an empty one.
    fn slots(&self) -> Vec<Option<u64>> {
        Vec::new()
    }
    /// The small picture saved with a slot's state, as a PNG file.
    fn slot_picture(&self, _slot: u8) -> Option<Pixels> {
        None
    }
    /// Changes when a slot's picture arrives after its state.
    fn pictures_written(&self) -> u64 {
        0
    }
    /// The session takes [`HostCommand::Pointer`].
    fn pointer(&self) -> bool {
        false
    }
    /// Whether the pointer can be calibrated here, and automatically.
    fn calibration(&self) -> (bool, bool) {
        (false, false)
    }
    fn calibrate(&mut self, _action: CalibrationAction) -> Result<(), String> {
        Err("Pointer calibration unavailable.".into())
    }
    fn calibration_action(&mut self, action: CalibrationAction) {
        match self.calibrate(action) {
            Ok(())
                if matches!(
                    action,
                    CalibrationAction::Start | CalibrationAction::StartAuto
                ) && self.home().is_some() =>
            {
                self.toggle_home()
            }
            Err(error) => self.show_error(error),
            _ => {}
        }
    }
    fn show_error(&mut self, error: String);
    fn tools(&self) -> Vec<Kind> {
        Vec::new()
    }
    fn panel(&self, _: Kind) -> Result<Content, String> {
        Err("Page unavailable.".into())
    }
    fn panel_action(&mut self, _: panels::Action) -> Result<(), String> {
        Err("Action unavailable.".into())
    }
    fn pointer_options(&self) -> (bool, bool) {
        (self.pointer(), false)
    }
    /// The controller settings pages HOME offers (element key, name, page): the Controllers
    /// cards, Remote options and Connect a phone or DSU, as the home menu shows them.
    fn controller_pages(&self) -> Vec<(&'static str, &'static str, settings::Page)> {
        Vec::new()
    }
    /// Opens the settings pages at `page` over the HOME screen.
    fn open_settings(&mut self, _page: settings::Page) {}
    /// The running game's name.
    fn game(&self) -> &str {
        ""
    }
    /// The HOME screen beside the settings it reads and saves.
    fn store(&mut self) -> (Option<&mut HomeScreen>, &mut dyn Store);
}

/// A setting the main page steps without opening the settings.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Quick {
    Volume,
    /// A display setting by its key.
    Display(&'static str),
}

/// Reads the settings the main page shows: when HOME opens, and after its settings pages.
pub(crate) fn read_quick<S: Shell>(s: &mut S) {
    let (Some(home), store) = s.store() else {
        return;
    };
    let mut quick = Settings::open(store);
    quick.page = settings::Page::Display;
    quick.status = store.dsu_status();
    home.quick = Some(quick);
}

fn step<S: Shell>(s: &mut S, quick: Quick, forward: bool) {
    let (Some(home), store) = s.store() else {
        return;
    };
    let Some(settings) = &mut home.quick else {
        return;
    };
    settings.quick_step(quick, forward, store);
    if let Some(error) = settings.error.take() {
        s.show_error(error);
    }
}

/// Keeps the clock and the player cards current while HOME shows, once a second; true when it
/// is time to draw again. A closed HOME asks for nothing.
pub(crate) fn tick<S: Shell>(s: &mut S, tx: &mut Tx) -> bool {
    let pictures = look_at_pictures(s);
    look_at_controllers(s, tx) | pictures
}

/// Reads the slots' pictures when the save page opens and when one arrives.
fn look_at_pictures<S: Shell>(s: &mut S) -> bool {
    if s.home().is_none_or(|home| home.page != Page::Save) {
        return false;
    }
    let now = (s.slots(), s.pictures_written());
    let Some(home) = s.home_mut() else {
        return false;
    };
    let before = home.pictured.replace(now.clone());
    if before.as_ref() == Some(&now) {
        return false;
    }
    let mut old = std::mem::take(&mut home.pictures);
    old.resize(now.0.len(), None);
    let same = |slot: usize| {
        before
            .as_ref()
            .is_none_or(|(slots, _)| slots.get(slot) == now.0.get(slot))
    };
    let pictures = old
        .into_iter()
        .enumerate()
        .map(|(slot, old)| {
            now.0[slot]?;
            old.filter(|_| same(slot))
                .or_else(|| s.slot_picture(slot as u8 + 1))
        })
        .collect();
    if let Some(home) = s.home_mut() {
        home.pictures = pictures;
    }
    true
}

fn look_at_controllers<S: Shell>(s: &mut S, tx: &mut Tx) -> bool {
    const EVERY: std::time::Duration = std::time::Duration::from_secs(1);
    let (Some(home), store) = s.store() else {
        return false;
    };
    if let Some(at) = home.ticked
        && at.elapsed() < EVERY
    {
        tx.wake_after(EVERY.saturating_sub(at.elapsed()));
        return false;
    }
    home.ticked = Some(rune::time::Instant::now());
    tx.wake_after(EVERY);
    if let Some(quick) = &mut home.quick {
        quick.sources = store.sources();
        quick.status = store.dsu_status();
    }
    true
}

/// The controller pages a platform with controller settings offers in HOME.
pub(crate) const CONTROLLER_PAGES: [(&str, &str, settings::Page); 3] = [
    ("home-controllers", "Controllers", settings::Page::Controls),
    (
        "home-remote-options",
        "Remote options",
        settings::Page::Remotes,
    ),
    (
        "home-dsu",
        "Network controllers",
        settings::Page::Controllers,
    ),
];

/// Walks up the shared settings pages; leaving the one HOME opened comes back to HOME.
pub(crate) fn settings_back<S: Shell>(s: &mut S) {
    let opened = s.home().and_then(|home| home.opened);
    let Some(settings) = s.settings_mut() else {
        return;
    };
    let busy = settings.capturing.is_some() || settings.typing.is_some();
    if !busy && (settings.page == settings::Page::List || Some(settings.page) == opened) {
        cue::play(Cue::Back);
        s.close_settings();
    } else {
        settings.back();
    }
}

/// What a HOME screen button does.
#[derive(Clone, Copy, Debug)]
enum Action {
    Open(Kind),
    /// Yes to what HOME asked, and no.
    Confirm,
    Cancel,
    Menu,
    Reset,
    Sync,
    /// Reset and keep no resume state (spec 06e section 5).
    Fresh,
    StopRecording,
    Page(Page),
    Save(u8),
    Load(u8),
    Pointer(PointerAction),
    /// Start the calibration: manual, or (true) automatic.
    Calibrate(bool),
    /// Open a settings page (the button's element key, and the page).
    Settings(&'static str, settings::Page),
    /// Open the page of the controller on a player's card.
    Player(settings::Page, usize),
}

impl Action {
    /// The button's element key, for tests and tree dumps.
    fn key(self) -> String {
        match self {
            Action::Confirm => "home-confirm".into(),
            Action::Cancel => "home-cancel".into(),
            Action::Open(kind) => format!("home-{kind:?}"),
            Action::Menu => "home-menu".into(),
            Action::Reset => "home-reset".into(),
            Action::Sync => "home-sync".into(),
            Action::Fresh => "home-fresh".into(),
            Action::StopRecording => "home-stop-recording".into(),
            Action::Page(Page::Main) => "home-back".into(),
            Action::Page(Page::Save) => "home-page-save".into(),
            Action::Page(Page::Controller) => "home-page-controller".into(),
            Action::Calibrate(false) => "home-calibrate".into(),
            Action::Calibrate(true) => "home-auto-calibrate".into(),
            Action::Pointer(PointerAction::ResetCalibration) => "home-pointer-reset".into(),
            Action::Pointer(PointerAction::ClearAutomatic) => "home-pointer-clear".into(),
            Action::Pointer(PointerAction::RecenterDsu) => "home-pointer-recenter".into(),
            Action::Save(slot) => format!("home-save-{slot}"),
            Action::Load(slot) => format!("home-load-{slot}"),
            Action::Settings(key, _) => key.into(),
            Action::Player(_, n) => format!("home-player-{n}"),
        }
    }
}

/// The controller page's buttons: the settings pages, the device pages and the pointer's
/// tools, as far as this window has them.
fn controller_actions(home: &HomeScreen) -> Vec<(Glyph, &'static str, Action)> {
    let mut list = Vec::new();
    for &(key, name, page) in &home.pages {
        let icon = match page {
            settings::Page::Phone => Glyph::Phone,
            settings::Page::Remotes => Glyph::Remote,
            _ => Glyph::Pad,
        };
        list.push((icon, name, Action::Settings(key, page)));
    }
    for &kind in &home.tools {
        if matches!(kind, Kind::Phones | Kind::Motion | Kind::Pads) {
            let icon = match kind {
                Kind::Pads => Glyph::Pad,
                _ => Glyph::Phone,
            };
            list.push((icon, kind.name(), Action::Open(kind)));
        }
    }
    let (manual, automatic) = home.calibration;
    for (show, icon, name, action) in [
        (
            manual,
            Glyph::Target,
            "Calibrate pointer",
            Action::Calibrate(false),
        ),
        (
            automatic,
            Glyph::Target,
            "Auto-calibrate",
            Action::Calibrate(true),
        ),
        (
            home.reset_pointer,
            Glyph::Reset,
            "Reset calibration",
            Action::Pointer(PointerAction::ResetCalibration),
        ),
        (
            home.clear_auto,
            Glyph::Cross,
            "Clear auto calibration",
            Action::Pointer(PointerAction::ClearAutomatic),
        ),
        (
            home.pointer,
            Glyph::Target,
            "Recenter phone pointer",
            Action::Pointer(PointerAction::RecenterDsu),
        ),
    ] {
        if show {
            list.push((icon, name, action));
        }
    }
    list
}

/// The game's place is kept when it goes back to the Wii Menu (spec 06e section 5).
fn keeps_place<S: Shell>(s: &S) -> bool {
    let quick = s.home().and_then(|home| home.quick.as_ref());
    s.save_states() && quick.is_some_and(|quick| !quick.disc.resume_off)
}

/// `action` would lose something, so HOME asks first.
fn asks<S: Shell>(s: &S, action: Action) -> bool {
    match action {
        Action::Reset | Action::Fresh => true,
        Action::Menu => !s.main_screen() && !keeps_place(s),
        Action::Save(slot) => s
            .slots()
            .get(usize::from(slot - 1))
            .is_some_and(Option::is_some),
        _ => false,
    }
}

fn act<S: Shell>(s: &mut S, action: Action) {
    if asks(s, action) {
        cue::play(Cue::Dialog);
        if let Some(home) = s.home_mut() {
            home.asking = Some(action);
        }
        // No comes first.
        s.focus().put(Some(&Action::Cancel.key()));
        return;
    }
    perform(s, action);
}

/// HOME is asking whether to go on: Escape then answers no, and HOME stays.
pub(crate) fn asking<S: Shell>(s: &S) -> bool {
    s.home().is_some_and(|home| home.asking.is_some())
}

/// Closes the question; the focus goes back to the button that asked.
fn answer<S: Shell>(s: &mut S) -> Option<Action> {
    let asked = s.home_mut()?.asking.take()?;
    s.focus().put(Some(&asked.key()));
    Some(asked)
}

fn perform<S: Shell>(s: &mut S, action: Action) {
    match action {
        Action::Confirm => {
            if let Some(action) = answer(s) {
                perform(s, action);
            }
        }
        Action::Cancel => {
            cue::play(Cue::Back);
            answer(s);
        }
        Action::Open(kind) => {
            let content = s.panel(kind);
            if let Some(home) = s.home_mut() {
                home.panel = Some(Panel::new(kind, content));
                cue::play(Cue::Dialog);
            }
        }
        Action::Menu => s.return_to_menu(),
        Action::Sync => s.press_sync(),
        Action::Reset => {
            s.command(HostCommand::Reset);
            s.toggle_home();
        }
        Action::Fresh => {
            s.command(HostCommand::StartFresh);
            s.toggle_home();
        }
        Action::StopRecording => {
            s.command(HostCommand::StopRecording);
            // The button goes away.
            s.focus().put(Some(&Action::Menu.key()));
        }
        Action::Page(page) => {
            let pointer = s.pointer();
            let calibration = s.calibration();
            let tools = s.tools();
            let (reset_pointer, clear_auto) = s.pointer_options();
            let pages = s.controller_pages();
            cue::play(if page == Page::Main {
                Cue::Back
            } else {
                Cue::Screen
            });
            if let Some(home) = s.home_mut() {
                home.pages = pages;
                home.tools = tools;
                home.reset_pointer = reset_pointer;
                home.clear_auto = clear_auto;
                let from = std::mem::replace(&mut home.page, page);
                home.pointer = pointer;
                home.calibration = calibration;
                // Back at the main page, the focus is where it left.
                s.focus().put(came_from(page, from));
            }
        }
        Action::Pointer(action) => s.command(HostCommand::Pointer(action)),
        Action::Calibrate(false) => s.calibration_action(CalibrationAction::Start),
        Action::Calibrate(true) => s.calibration_action(CalibrationAction::StartAuto),
        Action::Save(slot) => s.command(HostCommand::SaveState(slot)),
        Action::Load(slot) => s.command(HostCommand::LoadState(slot)),
        Action::Settings(_, page) | Action::Player(page, _) => {
            if let Some(home) = s.home_mut() {
                home.opened = Some(page);
            }
            cue::play(Cue::Screen);
            s.open_settings(page);
        }
    }
}

/// The main page's tile that led to `from`, on the way back to it.
fn came_from(to: Page, from: Page) -> Option<&'static str> {
    match (to, from) {
        (Page::Main, Page::Save) => Some("home-page-save"),
        (Page::Main, Page::Controller) => Some("home-page-controller"),
        _ => None,
    }
}

fn panel_action<S: Shell>(s: &mut S, action: panels::Action) {
    let Some(home) = s.home_mut() else { return };
    let Some(panel) = &mut home.panel else { return };
    let Some(action) = panel.resolve(action) else {
        return;
    };
    if action == panels::Action::Back {
        cue::play(Cue::Back);
        home.panel = None;
        return;
    }
    let kind = panel.kind;
    let result = s.panel_action(action);
    let content = s.panel(kind);
    if let Some(panel) = s.home_mut().and_then(|home| home.panel.as_mut()) {
        panel.message = result.err().unwrap_or_default();
        panel.update(content);
    }
}

/// Gamepad and arrow-key movement over the page's controls, or the open settings page's
/// controls.
pub(crate) fn navigate<S: Shell>(s: &mut S, step: Navigate, tx: &mut Tx) {
    if s.title_step(step, tx) {
        return;
    }
    if s.home().is_some_and(|home| home.panel.is_none())
        && let Some(settings) = s.settings_mut()
    {
        if step == Navigate::Back {
            // DSU typing ends first, then the page goes up, then HOME's controller page.
            if settings.typing.is_some() {
                cue::play(Cue::Back);
                settings.typing = None;
            } else {
                settings_back(s);
            }
        } else if matches!(step, Navigate::PageLeft | Navigate::PageRight) {
            settings.turn_page(step == Navigate::PageRight);
        } else {
            crate::focus::navigate(s, step, tx);
        }
        return;
    }
    let Some(home) = s.home_mut() else { return };
    if let Some(panel) = &mut home.panel {
        if let Some(action) = panel.navigate(step) {
            cue::pressed(|| panel_action(s, action));
        }
        return;
    }
    match step {
        Navigate::Back if home.asking.is_some() => act(s, Action::Cancel),
        Navigate::Back => match home.page {
            Page::Main => s.toggle_home(),
            _ => act(s, Action::Page(Page::Main)),
        },
        // Nothing is chosen until the ring shows: the first press only shows it.
        Navigate::Select if s.focus().points_at_nothing() => {}
        Navigate::Select if s.focus().focused().is_none() => {
            crate::focus::navigate(s, Navigate::Down, tx);
        }
        Navigate::Menu | Navigate::PageLeft | Navigate::PageRight => {}
        step => {
            crate::focus::navigate(s, step, tx);
        }
    }
}
