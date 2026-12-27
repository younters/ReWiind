//! The game window (docs/rune-gui-rust.md): the game fills the window as a `NativeSurface`
//! element, keyboard and mouse go to the session through the `HostLink`, and HOME opens the
//! HOME screen over the paused game.

mod store;

use crate::art::{Art, Picture};
use crate::focus::{Focus, Focused};
use crate::frames::Sink;
use crate::handoff::{self, Handoff, WindowFrame};
use crate::home_screen::{self, HomeScreen, Shell};
use crate::keys;
use crate::main_screen::{self, Choice, Choices, Home, MainScreen, Place, Titled};
use crate::overlay::{self, Meter, Overlay};
use crate::panels::{self, Action, Content, Kind, Panel};
use crate::settings::{self, Host, Settings, Store as _};
use alchemii_runtime::desktop::host::{
    CalibrationAction, CalibrationState, DsuCalibration, HostCommand, HostEvent, HostLink,
    Navigate, WindowHost,
};
use rune::{
    AppSpec, Cx, Drag, El, ImageCache, Key, KeyEvent, NativeSurface, Phase, Pixels, PointerButton,
    PointerEvent, SurfaceFit, Tx, Waker, el,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct GameHost;

impl WindowHost for GameHost {
    fn run(&self, link: Arc<HostLink>) -> Result<(), String> {
        let overlay = match alchemii_runtime::desktop::user_setting(overlay::SETTING) {
            Ok(value) => Overlay::from_value(value.as_ref()),
            Err(error) => {
                eprintln!("overlay preferences: {error}");
                Overlay::default()
            }
        };
        // `ALCHEMII_RUNE_OVERLAY=on|off` shows or hides the overlay for timing runs without
        // touching the settings file (nothing is saved then).
        let forced = std::env::var("ALCHEMII_RUNE_OVERLAY").ok();
        let (overlay, save) = match forced.as_deref() {
            Some(on @ ("on" | "off")) => (
                Overlay {
                    shown: on == "on",
                    ..overlay
                },
                None,
            ),
            _ => (overlay, Some(save_overlay as fn(&Overlay))),
        };
        let initial = std::env::var(handoff::FRAME_ENV)
            .ok()
            .and_then(|value| serde_json::from_str::<WindowFrame>(&value).ok());
        let size = initial.map_or(FIRST_SIZE, WindowFrame::logical_size);
        let (app, handle) = build_app(link, overlay, save, Handoff::inherited(), size);
        let app = if let Some(frame) = initial {
            handoff::log("game requested frame", Some(frame));
            frame.launch(app)
        } else {
            app
        };
        // Rune ends a quitting app with `_exit` unless told otherwise. The session must get to
        // run its final save, and `desktop::run` to flush the save writer, after the window
        // closes (⌘Q, the close button, the session ending), so `try_run` has to return.
        rune::orderly_exit();
        crate::sound::start(crate::sound::Place::Game);
        *lock(&handle) = Some(app.handle());
        crate::unseen::run(app, (640., 480.))
    }
}

fn save_overlay(overlay: &Overlay) {
    if let Err(error) =
        alchemii_runtime::desktop::save_user_setting(overlay::SETTING, overlay.to_value())
    {
        eprintln!("overlay preferences: {error}");
    }
}

/// The same first size as the winit window (window.rs), so captures compare.
const FIRST_SIZE: (f32, f32) = (640., 480.);

/// The game window's app around `link`, as `run` opens it and as the headless tests drive it
/// (`App::headless_runtime`). The handle slot is filled by `run` only, so a test's window is
/// never brought to the front.
/// `save` keeps the overlay preferences when the shortcut shows or hides it.
#[cfg(test)]
pub(crate) fn app(
    link: Arc<HostLink>,
    overlay: Overlay,
    save: Option<fn(&Overlay)>,
) -> (rune::App<Game>, HandleSlot) {
    build_app(link, overlay, save, None, FIRST_SIZE)
}

fn build_app(
    link: Arc<HostLink>,
    overlay: Overlay,
    save: Option<fn(&Overlay)>,
    handoff: Option<Handoff>,
    size: (f32, f32),
) -> (rune::App<Game>, HandleSlot) {
    let surface = NativeSurface::new();
    let sink = Arc::new(Sink::new(surface.clone()));
    link.set_sink(sink.clone());
    let state = Game {
        #[cfg(target_os = "macos")]
        hand: Default::default(),
        link: link.clone(),
        surface,
        meter: Meter::new(sink.pushed()),
        sink,
        overlay,
        save_overlay: save,
        shortcut_held: false,
        scale: 1.0,
        home: None,
        home_check: None,
        settings: None,
        focus: Focus::default(),
        store: store::GameStore::new(link.clone()),
        restore_settings: false,
        calibration: CalibrationState::default(),
        mark: None,
        status: String::new(),
        notice: crate::notice::Notice::from_env(),
        recording: None,
        art: None,
        stats: std::env::var_os("ALCHEMII_RUNE_STATS").map(|_| std::time::Instant::now()),
        handle: Arc::new(Mutex::new(None)),
        window: Arc::new(Mutex::new(None)),
        geometry: None,
        handoff,
        first_present_pending: false,
        presented: false,
        // The headless tests draw no surface.
        pictured: cfg!(test),
        place: Place::from_env(),
        discs: std::env::var(main_screen::DISCS_ENV)
            .ok()
            .and_then(|discs| serde_json::from_str(&discs).ok())
            .unwrap_or_default(),
        title_open: false,
        guest_home: false,
        framed: std::cell::Cell::new(true),
        at_title: [false; 3],
        returning: false,
        covered: None,
        published: None,
        menu_after: std::env::var("ALCHEMII_RUNE_WII_MENU_AFTER")
            .ok()
            .and_then(|seconds| seconds.parse::<f64>().ok())
            .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
            .and_then(|after| std::time::Instant::now().checked_add(after)),
        home_after: std::env::var("ALCHEMII_RUNE_HOME_AFTER")
            .unwrap_or_default()
            .split(',')
            .filter_map(|seconds| seconds.trim().parse().ok())
            .map(|seconds| std::time::Instant::now() + Duration::from_secs_f64(seconds))
            .rev()
            .collect(),
        presses: main_screen::presses("ALCHEMII_RUNE_PRESS"),
    };
    let handle = state.handle.clone();
    let window_slot = state.window.clone();
    let input_link = link.clone();
    let mut spec = AppSpec::without_init(link.title().to_owned(), size, view);
    spec.min_size = Some((320.0, 240.0));
    spec.setup = Some(setup);
    spec.poll = Some(poll);
    spec.on_key = Some(on_key);
    let logging = state.stats.is_some();
    let app = spec
        .with_state(state)
        .chrome(rune::Chrome {
            // A press on the title bar's menu must not move the window.
            drag_regions: true,
            ..rune::Chrome::DEFAULT
        })
        // The game executable's arguments are its own, not Rune's.
        .args(Vec::new())
        .vsync(
            link.settings_context()
                .is_none_or(|settings| settings.startup_vsync),
        )
        // Shift presses reach `on_key` (the Nunchuk swing key).
        .modifier_keys()
        .on_visibility(|s: &mut Game, shown: bool, _tx: &mut Tx| {
            #[cfg(target_os = "macos")]
            s.hand.visible(shown, _tx);
            if s.stats.is_some() {
                eprintln!("rune window visible: {shown}");
            }
        })
        .on_window(move |window| *lock(&window_slot) = Some(window.clone()))
        .on_window_geometry(|s, geometry, _| {
            s.geometry = Some(WindowFrame::from_geometry(geometry));
            false
        })
        .on_window_focus(move |event| {
            input_link.update(|input| {
                input.focused = event.focused();
                if !input.focused {
                    input.keys.clear();
                    input.primary = false;
                    input.secondary = false;
                }
            });
            if logging {
                eprintln!("rune window focus: {}", event.focused());
            }
        });
    #[cfg(target_os = "macos")]
    let app = app.on_window_event(|s, e, tx| {
        if matches!(e, rune::WindowEvent::PointerMoved { .. }) {
            s.focus.rest_point();
        }
        s.hand.event(e, tx)
    });
    // The window can go first (its close button, ⌘Q): the menu takes its place at once.
    let app = app
        .on_close(|s, _tx| {
            #[cfg(target_os = "macos")]
            s.hand.leave(_tx);
            s.publish_return();
        })
        .on_quit(|s, _| s.publish_return());
    // The smallest swapchain on Wayland: every image of it is a whole window.
    #[cfg(target_os = "linux")]
    let app = {
        crate::refused::watch();
        app.frame_latency(1)
    };
    (app, handle)
}

pub(crate) struct Game {
    #[cfg(target_os = "macos")]
    hand: crate::pointer::Hand,
    /// `ALCHEMII_RUNE_HOME_AFTER=<seconds>[,<seconds>…]`: press HOME at those times (it opens,
    /// then closes the HOME screen) for unattended overlay checks; no input is synthesised.
    /// Latest first.
    home_after: Vec<std::time::Instant>,
    /// `ALCHEMII_RUNE_PRESS=<seconds>=<key>[,…]`: press HOME's control with that key at those
    /// times, as a controller's A does. Latest first.
    presses: Vec<(std::time::Instant, String)>,
    pub link: Arc<HostLink>,
    surface: NativeSurface,
    sink: Arc<Sink>,
    pub overlay: Overlay,
    save_overlay: Option<fn(&Overlay)>,
    pub meter: Meter,
    shortcut_held: bool,
    scale: f32,
    /// The HOME screen, while open.
    pub home: Option<HomeScreen>,
    /// A native HOME redraw awaiting presentation confirmation.
    home_check: Option<(std::time::Instant, bool)>,
    /// The home menu's controller pages, while HOME shows them.
    pub settings: Option<Settings>,
    focus: Focus<Game>,
    store: store::GameStore,
    /// The DSU calibration page saved: read the settings again when it closes.
    restore_settings: bool,
    /// The pointer calibration as the session last published it.
    calibration: CalibrationState,
    mark: crate::calibrate::MarkPixels,
    pub status: String,
    /// What the session says while HOME is closed.
    notice: crate::notice::Notice,
    /// Seconds of play recorded, as the session last published them.
    recording: Option<u64>,
    art: Option<(ImageCache, Art)>,
    /// `ALCHEMII_RUNE_STATS`: when the surface's draw counts were last logged.
    stats: Option<std::time::Instant>,
    /// Taken once to bring the window to the front: a game started from a menu or a terminal
    /// is what the player looks at, and Rune doesn't draw a window hidden behind others.
    handle: HandleSlot,
    window: Arc<Mutex<Option<rune::WindowHandle>>>,
    geometry: Option<WindowFrame>,
    handoff: Option<Handoff>,
    first_present_pending: bool,
    presented: bool,
    /// The game has drawn something: the cover it starts under is off.
    pictured: bool,
    /// The game stops for the menu or another game, and a cover fades in over it.
    returning: bool,
    covered: Option<std::time::Instant>,
    /// When the menu was told to come back.
    published: Option<std::time::Instant>,
    menu_after: Option<std::time::Instant>,
    /// What this window has to do with the main screen, when the menu that started it said.
    place: Option<Place>,
    /// What can be in the drive while this is the Wii Menu.
    discs: panels::Discs,
    /// The title bar's menu is open.
    title_open: bool,
    /// The game's own HOME Menu opens, as that menu last read it.
    guest_home: bool,
    /// The window has a title bar of its own (macOS, not in full screen).
    framed: std::cell::Cell<bool>,
    /// The pointer is at the title bar: over the picture there, on the bar, on its menu's button.
    /// They are apart because one is left as the next is entered.
    at_title: [bool; 3],
}

/// Where `run` leaves the app's handle for `poll` to bring the window forward once.
type HandleSlot = Arc<Mutex<Option<rune::AppHandle<Game>>>>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How long the game's window waits for the menu's once everything is written.
const MENU_WAIT: Duration = Duration::from_secs(3);
/// How long after the session's end the window is closed without a frame.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// A cover that stays longer than this says why.
const NOTE_AFTER: Duration = Duration::from_millis(600);

impl Game {
    fn check_home_presentation(&mut self) {
        self.home_check =
            (self.home.is_some() && self.usb_sync_available() && !crate::unseen::wanted())
                .then(|| (std::time::Instant::now(), false));
    }

    // A native renderer can fail without returning a window error. Keep
    // Escape usable even then. A lost presentation must not dismiss HOME.
    fn poll_home_presentation(&mut self, tx: &mut Tx) {
        let Some((started, waiting)) = self.home_check else {
            return;
        };
        if self.home.is_none() {
            self.home_check = None;
            return;
        }
        let remaining = Duration::from_secs(3).saturating_sub(started.elapsed());
        if remaining.is_zero() {
            self.home_check = None;
            eprintln!(
                "USB HOME display unconfirmed. Press Escape to close HOME and resume the game. F8 can also start SYNC during play."
            );
            return;
        }
        if !waiting {
            self.home_check = Some((started, true));
            tx.after_presented(move |s: &mut Game, outcome, _| {
                if s.home_check == Some((started, true))
                    && matches!(outcome, rune::PresentedOutcome::Presented(_))
                {
                    s.home_check = None;
                }
            });
            tx.wake_after(remaining);
        }
    }

    /// Tells the menu to come back, once. It need not wait for the game to be written away.
    fn publish_return(&mut self) {
        // The system ends this game, and nothing comes after it.
        if self.published.is_some() || alchemii_runtime::desktop::ending::requested() {
            return;
        }
        let Some(handoff) = &self.handoff else { return };
        let frame = self.frame();
        // With another disc the Wii Menu comes next again.
        let switching = handoff.disc_chosen().is_some()
            || self
                .link
                .leaving()
                .is_some_and(|title| title != alchemii_runtime::desktop::HOME_TITLE);
        handoff::log("game returning", frame);
        if let Err(error) = handoff.return_to_menu(frame, switching) {
            eprintln!("return to Wii Menu: {error}");
        }
        self.published = Some(std::time::Instant::now());
    }

    /// The cover over the game and what it says.
    fn cover(&self) -> Option<(f32, Option<&'static str>)> {
        if let Some(at) = self.covered {
            let fade = Duration::from_secs_f64(crate::tokens::motion::HANDOFF);
            let past = at.elapsed();
            let opacity = (past.as_secs_f32() / fade.as_secs_f32()).min(1.);
            let note = (past >= NOTE_AFTER).then_some("Saving your place…");
            return Some((opacity, note));
        }
        (!self.pictured).then_some((1., Some("Loading…")))
    }
}

impl Game {
    /// Ends this title, for whatever comes next.
    fn end(&mut self) {
        self.returning = true;
        self.home = None;
        self.link.command(HostCommand::Menu);
    }

    /// Starts the Wii Menu again with another disc in its drive.
    fn insert_disc(&mut self, disc: usize) -> Result<(), String> {
        if disc >= self.discs.names.len() {
            return Err("No such disc.".into());
        }
        if disc != self.discs.chosen {
            let handoff = self.handoff.as_ref().ok_or("No drive here.")?;
            handoff
                .choose_disc(disc)
                .map_err(|error| error.to_string())?;
            self.end();
        } else if let Some(home) = &mut self.home {
            home.panel = None;
        }
        Ok(())
    }

    /// Has the menu go on with `main` once this title is over.
    fn choose_main(&self, main: MainScreen) {
        if let Some(handoff) = &self.handoff
            && let Err(error) = handoff.choose_main(main)
        {
            eprintln!("choose the home screen: {error}");
        }
    }

    fn save_guest_home(&mut self, guest: bool) -> Result<(), String> {
        let mut controls = self.store.controls()?;
        controls.guest_home = guest;
        self.store.save_controls(&controls)?;
        // This game has it from now on.
        self.link.command(HostCommand::ReloadControllers);
        Ok(())
    }
}

impl Titled for Game {
    fn choices(&self) -> Choices {
        // Only Wii games bring a HOME Menu (spec 06d section 5a).
        let wii = self.store.running_settings().is_some_and(|run| run.is_wii);
        Choices {
            home: self.place.map(|place| {
                Home::At(match place {
                    Place::WiiMenu => MainScreen::WiiMenu,
                    Place::Game(main) => main,
                })
            }),
            guest: wii.then_some(self.guest_home),
        }
    }

    fn title_open(&self) -> bool {
        self.title_open
    }

    fn choose(&mut self, choice: Choice, _: &mut Tx) {
        match (choice, self.place) {
            (Choice::Open, _) => {
                self.guest_home = self.store.controls().is_ok_and(|saved| saved.guest_home);
                self.title_open = true;
                main_screen::focus_on(self, true);
            }
            (Choice::Close, _) => {
                self.title_open = false;
                main_screen::focus_on(self, false);
            }
            // Leaving the Wii Menu is the choice; a game goes on.
            (Choice::Home(MainScreen::Alchemii), Some(Place::WiiMenu)) => {
                self.title_open = false;
                self.return_to_menu();
            }
            (Choice::Home(_), Some(Place::WiiMenu)) => self.title_open = false,
            (Choice::Home(main), Some(Place::Game(_))) => {
                self.place = Some(Place::Game(main));
                self.choose_main(main);
            }
            (Choice::Guest(guest), _) => match self.save_guest_home(guest) {
                Ok(()) => self.guest_home = guest,
                Err(error) => {
                    self.title_open = false;
                    self.status = error;
                }
            },
            (Choice::Home(_) | Choice::Add, _) => {}
        }
    }
}

impl Shell for Game {
    fn home(&self) -> Option<&HomeScreen> {
        self.home.as_ref()
    }

    fn home_mut(&mut self) -> Option<&mut HomeScreen> {
        self.home.as_mut()
    }

    #[track_caller]
    fn toggle_home(&mut self) {
        Game::toggle_home(self);
    }

    fn command(&mut self, command: HostCommand) {
        self.link.command(command);
    }

    fn return_to_menu(&mut self) {
        if self.main_screen() {
            self.choose_main(MainScreen::Alchemii);
        }
        self.end();
    }

    fn main_screen(&self) -> bool {
        self.place == Some(Place::WiiMenu)
    }

    fn title_band(&self, w: f32) -> Option<El> {
        (cfg!(target_os = "macos") && self.framed.get()).then(|| main_screen::drag_band(w))
    }

    fn title_menu(&self, w: f32, h: f32, aside: Option<[f32; 2]>) -> Option<El> {
        main_screen::view(self, w, h, aside)
    }

    fn title_menu_width(&self) -> f32 {
        main_screen::width(self)
    }

    fn title_step(&mut self, step: Navigate, tx: &mut Tx) -> bool {
        if self.title_open {
            main_screen::navigate(self, step, tx);
        }
        self.title_open
    }

    fn save_states(&self) -> bool {
        self.link.abilities().save_states
    }

    fn usb_sync_available(&self) -> bool {
        self.link.abilities().usb_sync
    }

    fn press_sync(&mut self) {
        if self.usb_sync_available()
            && let Some(home) = &mut self.home
        {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            home.sync_until = Some(deadline);
            self.link.command(HostCommand::SyncUntil(deadline));
            self.check_home_presentation();
        }
    }

    fn slots(&self) -> Vec<Option<u64>> {
        self.link.slots()
    }

    fn slot_picture(&self, slot: u8) -> Option<Pixels> {
        let bytes = std::fs::read(self.link.slot_picture(slot)?).ok()?;
        let (cache, _) = self.art.as_ref()?;
        Some(cache.load(bytes).pixels().clone())
    }

    fn pictures_written(&self) -> u64 {
        self.link.pictures_written()
    }

    fn recording(&self) -> bool {
        self.recording.is_some()
    }

    fn tools(&self) -> Vec<Kind> {
        let mut kinds = vec![Kind::Downloads];
        if self.link.motion().is_some() {
            kinds.push(Kind::Motion);
        }
        kinds
    }

    fn panel(&self, kind: Kind) -> Result<Content, String> {
        match kind {
            Kind::Motion => {
                let motion = self.link.motion().ok_or("No Wii Remotes.")?;
                Ok(Content::Motion {
                    extensions: motion.extensions,
                    strength: motion.strength,
                })
            }
            Kind::Downloads => Ok(Content::Downloads {
                recording: true,
                report: false,
                capture: false,
            }),
            Kind::Dsu(server, slot) => Ok(Content::Dsu {
                touch: self
                    .link
                    .controllers()
                    .and_then(|status| status.dsu_touch.get(server).copied())
                    .and_then(|slots| slots.get(slot).copied().flatten()),
            }),
            Kind::Disc => Ok(Content::Disc(self.discs.clone())),
            _ => Err("Page unavailable.".into()),
        }
    }

    fn panel_action(&mut self, action: Action) -> Result<(), String> {
        if let Action::Insert(disc) = action {
            return self.insert_disc(disc);
        }
        if action == Action::Recording {
            self.command(HostCommand::SaveRecording);
            return Ok(());
        }
        let open = self.home.as_ref().and_then(|home| home.panel.as_ref());
        if let Some(Kind::Dsu(server, slot)) = open.map(|panel| panel.kind) {
            let action = match action {
                Action::MotionSign => DsuCalibration::MotionSign,
                Action::Bounds(a, b) => DsuCalibration::Bounds(a, b),
                _ => return Err("Action unavailable.".into()),
            };
            self.restore_settings = true;
            self.command(HostCommand::DsuCalibrate {
                server: u8::try_from(server).map_err(|_| "No such server.")?,
                slot: u8::try_from(slot).map_err(|_| "No such slot.")?,
                action,
            });
            return Ok(());
        }
        let mut motion = self.link.motion().ok_or("No Wii Remotes.")?;
        match action {
            Action::Extension(i, on) if i < 4 && motion.extensions[i].is_some() => {
                motion.extensions[i] = Some(on)
            }
            Action::Swing(strength) => motion.strength = strength,
            _ => return Err("Action unavailable.".into()),
        }
        self.link.set_motion(motion);
        self.status = "Changes apply for this session.".into();
        self.command(HostCommand::SetMotion { motion });
        Ok(())
    }

    fn pointer(&self) -> bool {
        true
    }

    fn calibration(&self) -> (bool, bool) {
        (self.calibration.available, self.calibration.auto_available)
    }

    fn calibrate(&mut self, action: CalibrationAction) -> Result<(), String> {
        self.link.calibrate(action);
        Ok(())
    }
    fn show_error(&mut self, error: String) {
        self.status = error;
    }

    fn controller_pages(&self) -> Vec<(&'static str, &'static str, settings::Page)> {
        if self.link.controllers().is_some() {
            // The manual DSU page is behind Controllers, as Advanced.
            let mut pages = home_screen::CONTROLLER_PAGES.to_vec();
            pages.retain(|(_, _, page)| *page != settings::Page::Controllers);
            pages.push(("home-phone", "Connect a phone", settings::Page::Phone));
            pages
        } else {
            Vec::new()
        }
    }

    fn open_settings(&mut self, page: settings::Page) {
        let mut settings = Settings::open(&mut self.store);
        settings.page = page;
        self.settings = Some(settings);
        self.status.clear();
    }

    fn game(&self) -> &str {
        // The name the menu knows, else the window's title without the app, which has the ID.
        static NAME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        let title = self.link.title();
        NAME.get_or_init(|| std::env::var(alchemii_runtime::desktop::NAME_ENV).ok())
            .as_deref()
            .unwrap_or_else(|| title.strip_prefix("Alchemii · ").unwrap_or(title))
    }

    fn store(&mut self) -> (Option<&mut HomeScreen>, &mut dyn settings::Store) {
        (self.home.as_mut(), &mut self.store)
    }
}

impl Focused for Game {
    fn focus(&self) -> &Focus<Self> {
        &self.focus
    }
}

impl Host for Game {
    fn settings(&self) -> Option<&Settings> {
        self.settings.as_ref()
    }

    fn settings_mut(&mut self) -> Option<&mut Settings> {
        self.settings.as_mut()
    }

    fn save_settings(&mut self) {
        let Some(settings) = &mut self.settings else {
            return;
        };
        settings.save(&mut self.store);
        if settings.page == settings::Page::Overlay && settings.error.is_none() {
            self.overlay = settings.overlay.clone();
        }
        if self.store.take_saved() {
            self.status = "Applying…".into();
            self.store.apply();
        }
    }

    fn offers(&self, kind: Kind) -> bool {
        if kind == Kind::Downloads {
            return true;
        }
        let Kind::Dsu(server, slot) = kind else {
            return false;
        };
        self.link.controllers().is_some_and(|status| {
            !status.dsu_overridden
                && status
                    .dsu
                    .get(server)
                    .and_then(|server| server.slots.get(slot))
                    .is_some_and(|slot| slot.enabled)
        })
    }

    fn open_panel(&mut self, kind: Kind) {
        let content = self.panel(kind);
        if let Some(home) = &mut self.home {
            home.panel = Some(Panel::new(kind, content));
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
        "Saved changes apply to this game now unless marked “Next launch”."
    }
}

impl Game {
    /// Reads the controller pages again, on the same page (after the DSU calibration saved).
    fn reopen_settings(&mut self) {
        if let Some(page) = self.settings.as_ref().map(|settings| settings.page) {
            self.open_settings(page);
        }
    }

    fn frame(&self) -> Option<WindowFrame> {
        WindowFrame::sample(lock(&self.window).as_ref(), self.geometry)
    }

    /// Opens or closes the HOME screen and pauses or resumes the session. The only sender of
    /// `Pause`; with `ALCHEMII_RUNE_STATS` each call logs its caller.
    #[track_caller]
    pub(crate) fn toggle_home(&mut self) {
        let open = self.home.is_none();
        if self.stats.is_some() {
            eprintln!(
                "rune home: {} (from {})",
                if open { "open" } else { "closed" },
                std::panic::Location::caller()
            );
        }
        self.home = open.then(HomeScreen::default);
        self.sink.cover(open && self.usb_sync_available());
        self.check_home_presentation();
        self.focus.put(None);
        self.focus.hide();
        self.focus.forget_point();
        home_screen::read_quick(self);
        crate::cue::play(if open {
            crate::cue::Cue::HomeOpen
        } else {
            crate::cue::Cue::HomeClose
        });
        self.settings = None;
        self.link.command(HostCommand::Pause(open));
        // HOME takes over a line that is still there.
        self.status = self.notice.take();
        if open {
            // Nothing held reaches the paused guest, and nothing stays held after it resumes.
            self.link.update(|input| {
                input.keys.clear();
                input.primary = false;
                input.secondary = false;
            });
        }
    }
}

fn setup(s: &mut Game, waker: Waker) {
    let cache = ImageCache::new(waker.clone());
    let art = Art::load(&cache);
    s.art = Some((cache, art));
    s.surface.set_waker(waker.clone());
    // A paused game pushes no frames, so nothing else wakes the shell for a timed HOME press.
    let presses = s.presses.iter().map(|(at, _)| *at);
    for at in s
        .home_after
        .iter()
        .copied()
        .chain(s.menu_after)
        .chain(presses)
    {
        let waker = waker.clone();
        std::thread::spawn(move || {
            std::thread::sleep(at.saturating_duration_since(std::time::Instant::now()));
            waker();
        });
    }
    // `poll` closes the window once the session has ended, but it runs only when the window may
    // draw. On Wayland that never comes while the display is asleep, so the handle closes it
    // then, from outside a frame. A window that is already gone ignores this.
    let handle = lock(&s.handle).clone();
    let link = Arc::downgrade(&s.link);
    let ending = std::sync::atomic::AtomicBool::new(false);
    s.link.set_waker(move || {
        waker();
        if link.upgrade().is_some_and(|link| link.stopped())
            && !ending.swap(true, std::sync::atomic::Ordering::Relaxed)
            && let Some(handle) = handle.clone()
        {
            std::thread::spawn(move || {
                std::thread::sleep(CLOSE_WAIT);
                handle.close();
            });
        }
    });
}

fn poll(s: &mut Game, _: f64, tx: &mut Tx) -> bool {
    if let Some(handle) = lock(&s.handle).take() {
        crate::unseen::front(&handle);
    }
    let mut changed = false;
    if crate::unseen::wanted()
        && !s.presented
        && s.sink.pushed() > 0
        && let Some(handoff) = &s.handoff
    {
        s.presented = true;
        handoff::log("game presented", None);
        if let Err(error) = handoff.present_game(None) {
            eprintln!("game presentation: {error}");
        }
    }
    if !s.pictured && (s.surface.counts().0 > 0 || crate::unseen::wanted() && s.sink.pushed() > 0) {
        s.pictured = true;
        changed = true;
    }
    if s.link.leaving().is_some() && !s.returning {
        s.returning = true;
        s.home = None;
        changed = true;
    }
    if s.returning {
        let at = *s.covered.get_or_insert_with(std::time::Instant::now);
        s.publish_return();
        // Until the fade is over and the note is there.
        changed |= at.elapsed() < NOTE_AFTER + Duration::from_millis(100);
        tx.wake_after(Duration::from_millis(16));
    }
    if s.handoff.is_some()
        && !s.presented
        && !s.first_present_pending
        && tx.window_visible()
        && s.surface.counts().0 > 0
    {
        s.first_present_pending = true;
        tx.after_presented(|s: &mut Game, outcome, _| {
            s.first_present_pending = false;
            if matches!(outcome, rune::PresentedOutcome::Presented(_))
                && let Some(handoff) = &s.handoff
            {
                s.presented = true;
                let frame = s.frame();
                handoff::log("game presented", frame);
                if let Err(error) = handoff.present_game(frame) {
                    eprintln!("game presentation: {error}");
                }
            }
        });
    }
    if !s.returning
        && s.home_after
            .last()
            .is_some_and(|&at| std::time::Instant::now() >= at)
    {
        s.home_after.pop();
        s.toggle_home();
        changed = true;
    }
    if s.home.is_some()
        && let Some((_, key)) = s.presses.pop_if(|(at, _)| std::time::Instant::now() >= *at)
    {
        s.focus.show(&key);
        home_screen::navigate(s, Navigate::Select, tx);
        changed = true;
    }
    // The title bar's menu is there without HOME too.
    if s.home.is_none()
        && let Some((_, key)) = s
            .presses
            .pop_if(|(at, key)| key.starts_with("title-") && std::time::Instant::now() >= *at)
    {
        changed |= main_screen::press(s, &key, tx);
    }
    if s.home.is_some()
        && s.menu_after
            .is_some_and(|at| at <= std::time::Instant::now())
    {
        s.menu_after = None;
        s.return_to_menu();
        changed = true;
    }
    for event in s.link.take_events() {
        if s.returning {
            continue;
        }
        if let HostEvent::Point(at) = event {
            // A panel's own list and the calibration screens are for the buttons.
            if s.home.as_ref().is_some_and(|home| home.panel.is_none()) {
                changed |= s.focus.point(at, std::time::Instant::now());
            }
            continue;
        }
        if !crate::tokens::motion::reduced()
            && matches!(event, HostEvent::Home | HostEvent::Navigate(_))
        {
            tx.animated();
        }
        match event {
            HostEvent::Home => s.toggle_home(),
            HostEvent::Navigate(step) => home_screen::navigate(s, step, tx),
            HostEvent::Point(_) => {}
            HostEvent::Status(text) if s.home.is_some() => s.status = text,
            HostEvent::Status(text) => s.notice.say(text),
        }
        changed = true;
    }
    #[cfg(target_os = "macos")]
    s.hand.phone(s.focus.pointed(), tx);
    if let Some(home) = &mut s.home
        && let Some(deadline) = home.sync_until
    {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            home.sync_until = None;
            s.status = "Game paused. Select SYNC to pair again.".into();
            s.check_home_presentation();
            changed = true;
        } else {
            tx.wake_after(left);
        }
    }
    s.poll_home_presentation(tx);
    changed |= home_screen::tick(s, tx);
    if let Some(settings) = &mut s.settings {
        changed |= settings.refresh(&mut s.store);
        // The phone page saves by itself.
        if s.store.take_saved() {
            s.status = "Applying…".into();
            s.store.apply();
        }
    }
    let panel = s.home.as_ref().and_then(|home| home.panel.as_ref());
    match panel.map(|panel| panel.kind) {
        Some(kind @ Kind::Dsu(..)) => {
            let content = s.panel(kind);
            if let Some(panel) = s.home.as_mut().and_then(|home| home.panel.as_mut()) {
                changed |= panel.update(content);
            }
        }
        None if s.restore_settings => {
            s.restore_settings = false;
            s.reopen_settings();
            changed = true;
        }
        _ => {}
    }
    let calibration = s.link.calibration();
    if calibration != s.calibration {
        crate::calibrate::mark_pixels(&mut s.mark, calibration.screen.as_ref());
        s.calibration = calibration;
        changed = true;
    }
    let seen = s.home.is_none() && s.calibration.screen.is_none() && s.cover().is_none();
    changed |= s.notice.tick(seen, tx);
    let recording = s.link.recording();
    changed |= std::mem::replace(&mut s.recording, recording) != recording;
    if s.overlay.shown {
        changed |= s
            .meter
            .sample(std::time::Instant::now(), s.sink.pushed(), s.link.stats());
    }
    let stopped = s.link.stopped();
    if stopped && s.presented {
        s.publish_return();
    }
    // The window goes when the menu's is there. The game may still be writing then, without it.
    let menu = s.handoff.as_ref().is_some_and(Handoff::menu_presented);
    let waited = s.published.is_none_or(|at| at.elapsed() >= MENU_WAIT);
    if stopped && (menu || waited) || menu && s.link.leaving().is_some() {
        handoff::log("game closing", s.frame());
        #[cfg(target_os = "macos")]
        s.hand.leave(tx);
        tx.close_window();
    }
    if let Some(last) = s.stats
        && last.elapsed().as_secs() >= 2
    {
        let (submitted, completed) = s.surface.counts();
        let error = s.surface.last_error().unwrap_or_default();
        eprintln!(
            "rune surface: pushed {}, submitted {submitted}, completed {completed} {error}",
            s.sink.pushed()
        );
        s.stats = Some(std::time::Instant::now());
    }
    changed
}

fn on_key(s: &mut Game, event: &KeyEvent, tx: &mut Tx) -> bool {
    if s.returning {
        return true;
    }
    if s.stats.is_some() {
        eprintln!("rune key: {:?}", event.key);
    }
    if s.title_open {
        let step = match event.key {
            Key::Escape | Key::Backspace | Key::Home => Navigate::Back,
            Key::Left => Navigate::Left,
            Key::Right => Navigate::Right,
            Key::Up => Navigate::Up,
            Key::Down => Navigate::Down,
            Key::Enter => Navigate::Select,
            // A game may be played on.
            _ => return s.home.is_some(),
        };
        main_screen::navigate(s, step, tx);
        return true;
    }
    // Shift arrives as a modifier key, press and release both here: `swing_nunchuk` binds
    // left Shift (spec 06 §7.2).
    if let Key::Modifier { pressed, .. } = &event.key {
        if s.home.is_some() {
            return true;
        }
        let pressed = *pressed;
        return match keys::name(&event.key) {
            Some(name) => {
                s.link.update(|input| {
                    if pressed {
                        input.keys.insert(name);
                    } else {
                        input.keys.remove(&name);
                    }
                });
                true
            }
            None => false,
        };
    }
    // The controller pages over HOME: a Keys row or a typed field takes the key, Escape goes
    // back a page (HOME closes only from HOME itself).
    if s.home.as_ref().is_some_and(|home| home.panel.is_none())
        && let Some(settings) = &mut s.settings
    {
        if settings.keyed(&event.key) {
            return true;
        }
        let step = match event.key {
            Key::Home => {
                s.toggle_home();
                return true;
            }
            Key::Escape | Key::Backspace => Navigate::Back,
            Key::Left => Navigate::Left,
            Key::Right => Navigate::Right,
            Key::Up => Navigate::Up,
            Key::Down => Navigate::Down,
            Key::Enter => Navigate::Select,
            Key::PageUp => Navigate::PageLeft,
            Key::PageDown => Navigate::PageRight,
            _ => return true,
        };
        home_screen::navigate(s, step, tx);
        return true;
    }
    if matches!(event.key, Key::Escape | Key::Home) {
        // An open calibration screen takes Escape: it cancels the calibration (or the mark).
        if s.home.is_none()
            && let Some(screen) = &s.calibration.screen
        {
            let action = crate::calibrate::escape(screen);
            s.link.calibrate(action);
            return true;
        }
        if event.key == Key::Escape && home_screen::asking(s) {
            home_screen::navigate(s, Navigate::Back, tx);
            return true;
        }
        s.toggle_home();
        return true;
    }
    if s.home.is_none() && keys::name(&event.key).as_deref() == Some(s.overlay.shortcut.as_str()) {
        // Held keys repeat; the overlay flips once per press.
        if !s.shortcut_held {
            s.shortcut_held = true;
            s.overlay.shown = !s.overlay.shown;
            if let Some(save) = s.save_overlay {
                save(&s.overlay);
            }
        }
        return true;
    }
    if s.home.is_some() {
        let step = match event.key {
            Key::Left => Navigate::Left,
            Key::Right => Navigate::Right,
            Key::Up => Navigate::Up,
            Key::Down => Navigate::Down,
            Key::Enter => Navigate::Select,
            Key::Backspace => Navigate::Back,
            Key::PageUp => Navigate::PageLeft,
            Key::PageDown => Navigate::PageRight,
            _ => return true,
        };
        home_screen::navigate(s, step, tx);
        return true;
    }
    if event.mods.cmd || event.mods.ctrl {
        // Window shortcuts (quit, full screen) stay Rune's.
        return false;
    }
    match keys::name(&event.key) {
        Some(name) => {
            s.link.update(|input| {
                if name == "f8" && !input.keys.contains(&name) {
                    input.sync_presses += 1;
                }
                input.keys.insert(name);
            });
            true
        }
        None => false,
    }
}

fn key_up(s: &mut Game, event: &KeyEvent, _: &mut Tx) -> bool {
    if keys::name(&event.key).as_deref() == Some(s.overlay.shortcut.as_str()) {
        s.shortcut_held = false;
        return true;
    }
    match keys::name(&event.key) {
        Some(name) => {
            s.link.update(|input| {
                input.keys.remove(&name);
            });
            true
        }
        None => false,
    }
}

fn view(s: &Game, cx: &mut Cx<Game>) -> El {
    crate::pointer::begin();
    crate::theme::follow(cx.system_dark());
    crate::clock::follow(cx);
    let calibrating = s
        .home
        .is_none()
        .then_some(())
        .and(s.calibration.screen.as_ref());
    // Keep layout measurements during USB discovery, but give HOME the
    // whole window. Even a late native frame cannot paint over its controls.
    let covered = s.home.is_some() && s.usb_sync_available();
    let area = el().w_full().h_full();
    let mut game = if covered {
        area.key("home-backdrop").fill(handoff::BACKDROP)
    } else {
        area.key("game").native_surface(&s.surface, SurfaceFit::Fit)
    };
    if calibrating.is_some_and(crate::calibrate::hides_cursor) {
        game = game.cursor(rune::Cursor::Hidden);
    }
    let game = game
        .on_layout_tx(|s: &mut Game, [_, _, w, h], tx: &mut Tx| {
            let scale = tx.scale();
            s.scale = scale;
            let size = [(w * scale).round() as u32, (h * scale).round() as u32];
            s.link.update(|input| {
                input.size = size;
                input.scale = f64::from(scale);
            });
        })
        .on_pointer_move_local(|s: &mut Game, e: PointerEvent, _: &mut Tx| {
            let point = [f64::from(e.x * s.scale), f64::from(e.y * s.scale)];
            s.link.update(|input| input.cursor = Some(point));
            s.at_title[0] = e.y < 2. * main_screen::BAR;
        })
        .on_hover_change(|s: &mut Game, inside: bool, _: &mut Tx| {
            if !inside {
                s.at_title[0] = false;
                s.link.update(|input| input.cursor = None);
            }
        })
        .pointer_buttons([PointerButton::Secondary])
        .on_drag(|s: &mut Game, d: &mut Drag, tx: &mut Tx| {
            let point = [f64::from(d.x * s.scale), f64::from(d.y * s.scale)];
            let secondary = tx.button() == PointerButton::Secondary;
            let down = d.phase != Phase::Up;
            s.link.update(|input| {
                input.cursor = Some(point);
                if secondary {
                    input.secondary = down;
                } else {
                    if d.phase == Phase::Down {
                        input.primary_presses += 1;
                        input.primary_press_at = Some(point);
                    }
                    input.primary = down;
                }
            });
        });
    let mut root = el()
        .key("window")
        .w_full()
        .h_full()
        .fill(handoff::BACKDROP)
        .on_key_up(key_up)
        .child(game);
    let (w, h) = cx.window_size();
    s.focus.size.set((w, h));
    s.framed.set(!cx.is_full_screen());
    let at_title = |n: usize, part: El| {
        part.on_hover_change(move |s: &mut Game, inside: bool, _: &mut Tx| s.at_title[n] = inside)
    };
    // A cover over everything brings its own, and the window holds one under this name.
    if s.cover().is_none() {
        root = root.children(s.title_band(w).map(|band| at_title(1, band)));
    }
    #[cfg(test)]
    if !covered && let Some(picture) = tests::PICTURE.with_borrow(Clone::clone) {
        root = root.child(
            el().absolute(0., 0.)
                .size(w, h)
                .pixels_fit(&picture, SurfaceFit::Fill),
        );
    }
    #[cfg(target_os = "macos")]
    let buttons = if cx.is_full_screen() {
        0.
    } else {
        crate::tokens::TITLE_BAR
    };
    #[cfg(not(target_os = "macos"))]
    let buttons = 0.;
    // The title bar's menu stands at the right, over HOME as well, so that nothing jumps.
    let buttons = [
        buttons,
        if s.framed.get() && s.choices().any() {
            main_screen::BAR
        } else {
            0.
        },
    ];
    if !s.returning
        && let Some((opacity, note)) = s.cover()
    {
        root = root
            .child(handoff::cover(w, h, opacity, note))
            .children(s.title_band(w));
    }
    // The overlay's settings page shows it as edited instead.
    let editing = s
        .settings
        .as_ref()
        .is_some_and(crate::settings::Settings::edits_overlay);
    if !editing && let Some(panel) = overlay::view(&s.overlay, &s.meter, w, h, buttons) {
        root = root.child(panel);
    }
    // HOME has Stop recording instead, and its Close button is where the mark would be.
    if s.home.is_none()
        && let Some(seconds) = s.recording
    {
        root = root.child(overlay::recording(seconds, &s.overlay, w, buttons));
    }
    if let Some(screen) = calibrating {
        let mark = s.mark.as_ref().map(|(_, pixels)| pixels);
        root = root.child(crate::calibrate::view::<Game>(
            screen,
            mark,
            Some(s.scale),
            w,
            h,
        ));
    }
    if s.home.is_none() && calibrating.is_none() && s.cover().is_none() {
        root = root.child(s.notice.view(&s.overlay, w, h, buttons[0]));
    }
    // In full screen the picture has the whole screen, and HOME the menu.
    if s.home.is_none() && calibrating.is_none() && s.cover().is_none() && s.framed.get() {
        s.focus.begin();
        // It stands over the picture, so it shows only while the pointer is up there.
        let shown = s.title_open || s.at_title.contains(&true);
        root = root.children(main_screen::view(s, w, h, None).map(|menu| {
            if s.title_open {
                menu
            } else {
                at_title(2, menu.opacity(if shown { 1. } else { 0. }))
            }
        }));
        if s.title_open {
            root = root.children(s.focus.ring(1.));
        }
    }
    root = root.child(home_screen::view(s, w, h));
    crate::pointer::finish();
    #[cfg(target_os = "macos")]
    if s.home.is_some() {
        let framed = (!cx.is_full_screen()).then(|| cx.window_size());
        root = s
            .hand
            .draw(root, s.art.as_ref().map(|(_, art)| art), framed);
    }
    if s.returning
        && let Some((opacity, note)) = s.cover()
    {
        root = root
            .child(handoff::cover(w, h, opacity, note))
            .children(s.title_band(w));
    }
    root
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rune::{Env, Pixels, Runtime};

    thread_local! {
        /// Stands in for the game's picture in captures, which draw no native surface.
        pub(super) static PICTURE: std::cell::RefCell<Option<Pixels>> =
            const { std::cell::RefCell::new(None) };
    }

    /// A made-up game scene `w`×`h`, `at` a time of its day (0–1).
    fn scene(w: usize, h: usize, at: f32) -> Pixels {
        let mix = |a: [f32; 3], b: [f32; 3], t: f32| -> [f32; 3] {
            std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t.clamp(0., 1.))
        };
        let mut bytes = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
                let wide = u * w as f32 / h as f32;
                let high = mix([70., 150., 235.], [60., 40., 120.], at);
                let mut c = mix(
                    high,
                    mix([200., 235., 250.], [255., 150., 90.], at),
                    v * 1.7,
                );
                let sun = ((wide - 1.25).powi(2) + (v - 0.2 - at * 0.2).powi(2)).sqrt();
                c = mix([255., 250., 215.], c, (sun - 0.06) * 18.);
                for (n, (base, wave, near)) in [
                    (0.56, 3.1, [110., 160., 170.]),
                    (0.66, 4.7, [70., 150., 90.]),
                    (0.78, 2.3, [50., 175., 70.]),
                ]
                .into_iter()
                .enumerate()
                {
                    let ridge = base + 0.06 * (wide * wave + n as f32 * 2. + at * 5.).sin();
                    if v > ridge {
                        c = mix(near, [30., 80., 50.], (v - ridge) * 2. + at * 0.4);
                    }
                }
                let path = (wide - 0.8 - (v - 0.7) * 0.5).abs();
                if v > 0.76 && path < (v - 0.7) * 0.5 {
                    c = mix([225., 190., 130.], [120., 90., 80.], at);
                }
                let (dx, dy) = (wide - 0.86 - at * 0.3, v - 0.72);
                if dx.abs() < 0.035 && (-0.01..0.12).contains(&dy) {
                    c = [215., 50., 55.];
                }
                if dx.powi(2) + (dy + 0.04).powi(2) < 0.0016 {
                    c = [250., 205., 165.];
                }
                bytes.extend(c.map(|c| c as u8));
                bytes.push(255);
            }
        }
        let pixels = Pixels::new();
        pixels.set(w as u32, h as u32, bytes);
        pixels
    }

    fn window() -> (Arc<HostLink>, Runtime<Game>) {
        let link = Arc::new(HostLink::new("Test game"));
        let (app, _) = app(link.clone(), Overlay::default(), None);
        let mut rt = app.headless_runtime((640.0, 480.0), Env::new(false, 2.0));
        rt.frame(0.0);
        (link, rt)
    }

    fn press(rt: &mut Runtime<Game>, key: Key) {
        rt.key(KeyEvent {
            key,
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
    }

    /// The HOME screen is open in the state and drawn in the tree, or neither.
    fn home_open(rt: &Runtime<Game>) -> bool {
        let drawn = rt
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("home-overlay") && !e.exiting);
        assert_eq!(drawn, rt.state.home.is_some(), "tree and state disagree");
        drawn
    }

    /// The Wii Menu's window as the main screen, with a picture, and where it leaves its messages.
    fn main_window(name: &str) -> (Arc<HostLink>, Runtime<Game>, Handoff) {
        let dir = std::env::temp_dir().join(format!("alchemii-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (link, mut rt) = window();
        rt.state.place = Some(Place::WiiMenu);
        rt.state.handoff = Some(Handoff::new(dir.clone()));
        rt.invalidate();
        rt.frame(1. / 60.);
        (link, rt, Handoff::new(dir))
    }

    #[test]
    fn the_wii_menus_title_bar_leads_back_to_alchemii() {
        let (link, mut rt, handoff) = main_window("selector");
        // It is this one already.
        click(&mut rt, "title-menu");
        click(&mut rt, "title-home-wii");
        assert_eq!(link.take_commands(), []);
        click(&mut rt, "title-menu");
        click(&mut rt, "title-home-alchemii");
        assert_eq!(link.take_commands(), [HostCommand::Menu]);
        assert_eq!(handoff.main_chosen(), Some(MainScreen::Alchemii));
        handoff.clear().unwrap();
        assert_eq!(handoff.main_chosen(), None);
        std::fs::remove_dir_all(handoff.directory()).unwrap();
    }

    /// What an unattended check presses ends where a click does, and only lines on screen count.
    #[test]
    fn a_checks_presses_choose_in_the_title_bar_without_home() {
        let (link, mut rt, handoff) = main_window("selector-press");
        let keys = ["title-home-alchemii", "title-menu", "title-home-alchemii"];
        let now = std::time::Instant::now();
        rt.state.presses = keys.iter().rev().map(|key| (now, (*key).into())).collect();
        rt.frame(1. / 60.);
        assert!(!rt.state.title_open);
        rt.frame(1. / 60.);
        assert!(rt.state.title_open);
        assert_eq!(link.take_commands(), []);
        rt.frame(1. / 60.);
        assert_eq!(link.take_commands(), [HostCommand::Menu]);
        assert_eq!(handoff.main_chosen(), Some(MainScreen::Alchemii));
        // The window is covered now, and still has one title bar.
        rt.frame(1. / 60.);
        assert_eq!(rt.duplicate_keys(), []);
        std::fs::remove_dir_all(handoff.directory()).unwrap();
    }

    #[test]
    fn another_disc_starts_the_wii_menu_again() {
        let (link, mut rt, handoff) = main_window("disc");
        let mut names = vec!["Last played".to_owned(), "No disc".to_owned()];
        names.extend((1..=12).map(|n| format!("Game {n}")));
        rt.state.discs = panels::Discs { names, chosen: 0 };
        let open = |rt: &mut Runtime<Game>| {
            press(rt, Key::Escape);
            click(rt, "home-Disc");
        };
        open(&mut rt);
        // The one that is in the drive changes nothing.
        rt.state.panel_action(Action::Insert(0)).unwrap();
        assert!(rt.state.home.as_ref().unwrap().panel.is_none());
        assert_eq!(handoff.disc_chosen(), None);
        assert!(rt.state.panel_action(Action::Insert(99)).is_err());
        link.take_commands();

        rt.state.panel_action(Action::Insert(9)).unwrap();
        assert_eq!(link.take_commands(), [HostCommand::Menu]);
        assert_eq!(handoff.disc_chosen(), Some(9));
        // The main screen stays the Wii Menu, and the window covered.
        assert_eq!(handoff.main_chosen(), None);
        link.leave(alchemii_runtime::desktop::HOME_TITLE);
        rt.state.publish_return();
        assert!(handoff.switching());
        std::fs::remove_dir_all(handoff.directory()).unwrap();
    }

    /// A controller, a Remote and the keyboard reach it through HOME, which never asks: the Wii
    /// Menu has no place to lose.
    #[test]
    fn home_over_the_wii_menu_leads_back_to_alchemii() {
        let (link, mut rt, handoff) = main_window("selector-home");
        press(&mut rt, Key::Escape);
        assert!(text_under(&rt, "home-menu").contains("Alchemii"));
        rt.state.focus.show("home-menu");
        press(&mut rt, Key::Up);
        if rt.state.focus.focused().as_deref() == Some("home-close") {
            press(&mut rt, Key::Left);
        }
        assert_eq!(rt.state.focus.focused().as_deref(), Some("title-menu"));
        // It opens and closes over HOME, which stays.
        press(&mut rt, Key::Enter);
        assert!(rt.state.title_open);
        press(&mut rt, Key::Escape);
        assert!(!rt.state.title_open && rt.state.home.is_some());
        link.take_commands();
        click(&mut rt, "home-menu");
        assert_eq!(link.take_commands(), [HostCommand::Menu]);
        assert_eq!(handoff.main_chosen(), Some(MainScreen::Alchemii));
        std::fs::remove_dir_all(handoff.directory()).unwrap();
    }

    /// A game goes on; what was chosen last holds when it ends.
    #[test]
    fn a_game_keeps_the_home_screen_for_when_it_ends() {
        let (link, mut rt, handoff) = main_window("title-game");
        rt.state.place = Some(Place::Game(MainScreen::WiiMenu));
        rt.invalidate();
        click(&mut rt, "title-menu");
        click(&mut rt, "title-home-alchemii");
        assert_eq!(handoff.main_chosen(), Some(MainScreen::Alchemii));
        click(&mut rt, "title-home-wii");
        assert_eq!(handoff.main_chosen(), Some(MainScreen::WiiMenu));
        assert_eq!(link.take_commands(), []);
        assert!(rt.find("title-home-add").is_none());
        std::fs::remove_dir_all(handoff.directory()).unwrap();
    }

    /// Over a running game it stays out of the picture until the pointer goes up to it.
    #[test]
    fn the_title_bars_menu_shows_when_the_pointer_is_there() {
        let (_link, mut rt, handoff) = main_window("title-hover");
        let mut at = |x, y| {
            rt.pointer_move(x, y);
            rt.frame(1. / 60.);
            rt.state.at_title.contains(&true)
        };
        assert!(!at(500., 300.));
        assert!(at(500., 40.));
        assert!(at(500., 10.));
        assert!(!at(500., 300.));
        let (x, y) = rt.find("title-menu").unwrap();
        rt.pointer_move(x, y);
        // The button comes up under the pointer and stays.
        for _ in 0..4 {
            rt.frame(1. / 60.);
            assert!(rt.state.at_title.contains(&true));
        }
        rt.pointer_move(x + 1., y);
        rt.frame(1. / 60.);
        assert!(rt.state.at_title[2]);
        rt.pointer_leave();
        rt.frame(1. / 60.);
        assert!(!rt.state.at_title.contains(&true));
        std::fs::remove_dir_all(handoff.directory()).unwrap();
    }

    #[test]
    fn a_window_with_nothing_to_choose_has_no_menu() {
        let (_link, mut rt) = window();
        assert!(rt.find("title-menu").is_none());
        press(&mut rt, Key::Escape);
        assert!(rt.find("title-menu").is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_wii_menus_title_bar_moves_the_window_beside_the_selector() {
        let (_link, mut rt, handoff) = main_window("selector-drag");
        rt.pointer_down(500., 10.);
        assert_eq!(rt.take_titlebar_action(), Some(rune::TitlebarAction::Drag));
        rt.pointer_up(500., 10.);
        to_title(&mut rt);
        let (x, y) = rt.find("title-menu").unwrap();
        rt.pointer_down(x, y);
        assert_eq!(rt.take_titlebar_action(), None);
        rt.pointer_up(x, y);
        std::fs::remove_dir_all(handoff.directory()).unwrap();
    }

    #[test]
    fn escape_opens_and_closes_home_and_pauses_then_resumes_once_each() {
        let (link, mut rt) = window();
        assert!(!home_open(&rt));
        press(&mut rt, Key::Escape);
        assert!(home_open(&rt));
        assert_eq!(link.take_commands(), [HostCommand::Pause(true)]);
        press(&mut rt, Key::Escape);
        assert!(!home_open(&rt));
        assert_eq!(link.take_commands(), [HostCommand::Pause(false)]);
        // Redraws, focus changes and the buttons' press animations afterwards send nothing.
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(link.take_commands(), []);
    }

    #[test]
    fn usb_home_owns_each_frame_while_discovery_runs_and_after_it_pauses() {
        use alchemii_runtime::desktop::host::{Abilities, FrameSink};

        let (link, mut rt) = window();
        link.set_abilities(Abilities {
            usb_sync: true,
            save_states: false,
        });
        rt.set_viewport((621., 670.), 3.);
        crate::design::settle(&mut rt);
        let sink = rt.state.sink.clone();
        assert!(!sink.covered());
        for pass in 0..2 {
            press(&mut rt, Key::Escape);
            crate::design::settle(&mut rt);
            let before = sink.pushed();
            for frame in 0..12 {
                match frame {
                    1 | 5 => click(&mut rt, "home-sync"),
                    9 => {
                        rt.state.home.as_mut().unwrap().sync_until = Some(std::time::Instant::now())
                    }
                    _ => {}
                }
                // Simulate pending byte readbacks completing even after HOME
                // opened. No game frame should enter the native surface.
                sink.bytes(8, 8, 32, vec![frame; 8 * 8 * 4]);
                rt.invalidate();
                rt.frame(1. / 60.);
                assert!(home_open(&rt));
                assert!(sink.covered());
                assert_eq!(sink.pushed(), before);
                assert!(rt.find("game").is_none());
                assert!(rt.find("home-backdrop").is_some());
                assert!(rt.find("home-close").is_some());
                let (x, y) = rt.find("home-sync").unwrap();
                let (w, h, pixels) = rt
                    .capture_subtree_pixels("window")
                    .unwrap()
                    .to_rgba()
                    .unwrap();
                // Check actual painted contrast across the SYNC tile, so a
                // blank window with a retained hit target also fails.
                let row = (y * h as f32 / 670.) as usize;
                let col = (x * w as f32 / 621.) as usize;
                let radius = w as usize / 14;
                let half_height = h as usize / 24;
                let values = pixels
                    .chunks_exact(w as usize * 4)
                    .skip(row - half_height)
                    .take(half_height * 2)
                    .flat_map(|line| {
                        line[(col - radius) * 4..(col + radius) * 4]
                            .as_chunks::<4>()
                            .0
                    })
                    .map(|p| p[1]);
                let range = values.clone().max().unwrap() - values.min().unwrap();
                assert!(
                    range > 10,
                    "missing SYNC tile in pass {pass}, frame {frame}"
                );
            }
            assert!(text_under(&rt, "home-status").contains("Game paused"));
            // If Rune cannot confirm rendering, Escape must still be usable.
            rt.state.home_check = Some((std::time::Instant::now() - Duration::from_secs(4), true));
            rt.frame(1. / 60.);
            assert!(rt.state.home_check.is_none());
            assert!(home_open(&rt));
            press(&mut rt, Key::Escape);
            crate::design::settle(&mut rt);
            assert!(!home_open(&rt));
            assert!(!sink.covered());
            assert!(rt.find("game").is_some());
            sink.bytes(8, 8, 32, vec![255; 8 * 8 * 4]);
            assert_eq!(sink.pushed(), before + 1);
        }
    }

    #[test]
    fn usb_sync_keeps_home_open_for_repeated_clicks_and_bounded_pairing() {
        let (link, mut rt) = window();
        press(&mut rt, Key::Escape);
        assert!(rt.find("home-sync").is_none());
        assert!(rt.find("home-page-save").is_some());
        rt.state.press_sync();
        assert_eq!(link.input().sync_presses, 0);
        assert!(home_open(&rt));
        press(&mut rt, Key::Escape);
        link.take_commands();
        link.set_abilities(alchemii_runtime::desktop::host::Abilities {
            usb_sync: true,
            save_states: false,
        });
        for (i, (w, h, scale)) in [
            (640., 480., 3.),
            (320., 240., 3.),
            (480., 800., 3.),
            (1280., 720., 1.),
        ]
        .into_iter()
        .enumerate()
        {
            rt.set_viewport((w, h), scale);
            press(&mut rt, Key::Escape);
            crate::design::settle(&mut rt);
            assert!(home_open(&rt));
            assert_eq!(link.take_commands(), [HostCommand::Pause(true)]);
            assert!(rt.find("home-page-save").is_none());
            assert!(text_under(&rt, "home-sync").contains("SYNC"));
            let bounds = |rt: &Runtime<Game>, key: &str| {
                rt.elements()
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
                    .unwrap()
                    .rect
            };
            let [x, y, width, height] = bounds(&rt, "home-sync");
            assert!(
                x >= 0.
                    && y >= 0.
                    && width > 0.
                    && height > 0.
                    && x + width <= w
                    && y + height <= h
            );
            assert!(x + width <= bounds(&rt, "home-page-controller")[0]);
            let mut previous = None;
            for _ in 0..2 {
                let (cx, cy) = rt.find("home-sync").unwrap();
                let before = std::time::Instant::now();
                rt.pointer_move(cx, cy);
                rt.pointer_down(cx, cy);
                rt.frame(1. / 60.);
                rt.pointer_up(cx, cy);
                crate::design::settle(&mut rt);
                assert!(home_open(&rt));
                let deadline = rt.state.home.as_ref().unwrap().sync_until.unwrap();
                assert!(deadline >= before + Duration::from_secs(20));
                assert!(deadline <= std::time::Instant::now() + Duration::from_secs(20));
                assert!(previous.is_none_or(|old| deadline > old));
                previous = Some(deadline);
                assert_eq!(link.take_commands(), [HostCommand::SyncUntil(deadline)]);
                assert_eq!(link.input().sync_presses, 0, "no second press via F8");
                assert!(text_under(&rt, "home-top").contains("Game runs for 20s"));
                assert!(text_under(&rt, "home-status").contains("red SYNC button"));
                let [x, y, width, height] = bounds(&rt, "home-status");
                assert!(x >= 0. && y >= 0. && x + width <= w && y + height <= h);
            }
            // Exercise both close during discovery and close after expiry.
            if i % 2 == 0 {
                rt.state.home.as_mut().unwrap().sync_until = Some(std::time::Instant::now());
                crate::design::settle(&mut rt);
                assert!(home_open(&rt));
                assert!(rt.state.home.as_ref().unwrap().sync_until.is_none());
                assert!(text_under(&rt, "home-status").contains("Game paused"));
                assert!(link.take_commands().is_empty());
            }
            click(&mut rt, "home-close");
            crate::design::settle(&mut rt);
            assert!(!home_open(&rt));
            assert_eq!(link.take_commands(), [HostCommand::Pause(false)]);
        }
    }

    #[test]
    fn close_button_resumes_and_nothing_pauses_again_while_its_animation_settles() {
        let (link, mut rt) = window();
        link.event(HostEvent::Home);
        rt.frame(1.0 / 60.0);
        assert!(home_open(&rt));
        assert_eq!(link.take_commands(), [HostCommand::Pause(true)]);
        rt.frame(0.25);
        rt.pointer_move(10., 300.);
        assert_eq!(rt.cursor(), crate::art::NORMAL);
        let (x, y) = rt.find("home-close").unwrap();
        rt.pointer_move(x, y);
        assert_eq!(rt.cursor(), crate::art::SELECT);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.cursor(), crate::art::PRESSED);
        rt.pointer_up(x, y);
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
        assert!(!home_open(&rt));
        assert_ne!(rt.cursor(), crate::art::PRESSED);
        assert_eq!(link.take_commands(), [HostCommand::Pause(false)]);
    }

    #[test]
    fn home_held_keys_are_dropped_and_keys_while_open_stay_out_of_the_game() {
        let (link, mut rt) = window();
        press(&mut rt, Key::Text("x".into()));
        assert!(link.input().keys.contains("x"));
        press(&mut rt, Key::Escape);
        assert!(link.input().keys.is_empty());
        press(&mut rt, Key::Text("x".into()));
        assert!(link.input().keys.is_empty());
    }

    #[test]
    fn gamepad_navigation_walks_the_buttons_and_reset_resumes() {
        let (link, mut rt) = window();
        link.event(HostEvent::Home);
        rt.frame(1.0 / 60.0);
        // The first press shows the focus on Wii Menu, the second moves it to Reset.
        // Reset asks, with the focus on No; Yes is beside it.
        for step in [Navigate::Right, Navigate::Right, Navigate::Select] {
            navigate(&link, &mut rt, step);
        }
        assert!(crate::page::tests::shown(&rt, "home-question"));
        navigate(&link, &mut rt, Navigate::Select);
        assert!(
            !crate::page::tests::shown(&rt, "home-question") && home_open(&rt),
            "No resets nothing"
        );
        assert_eq!(rt.state.focus.focused().as_deref(), Some("home-reset"));
        for step in [Navigate::Select, Navigate::Right, Navigate::Select] {
            navigate(&link, &mut rt, step);
        }
        assert!(!home_open(&rt));
        assert_eq!(
            link.take_commands(),
            [
                HostCommand::Pause(true),
                HostCommand::Reset,
                HostCommand::Pause(false)
            ]
        );
    }

    #[test]
    fn saving_over_a_slot_asks_and_back_keeps_it() {
        let (link, mut rt) = window();
        link.set_abilities(alchemii_runtime::desktop::host::Abilities {
            save_states: true,
            usb_sync: false,
        });
        link.set_slots(vec![Some(1_797_000_000_000), None, None]);
        press(&mut rt, Key::Escape);
        click(&mut rt, "home-page-save");
        click(&mut rt, "home-save-1");
        assert!(crate::page::tests::shown(&rt, "home-question"));
        navigate(&link, &mut rt, Navigate::Back);
        assert!(!crate::page::tests::shown(&rt, "home-question") && home_open(&rt));
        // Escape says no too, rather than closing HOME.
        click(&mut rt, "home-save-1");
        press(&mut rt, Key::Escape);
        assert!(!crate::page::tests::shown(&rt, "home-question") && home_open(&rt));
        assert_eq!(link.take_commands(), [HostCommand::Pause(true)]);
        // An empty slot is saved at once.
        click(&mut rt, "home-save-2");
        click(&mut rt, "home-save-1");
        click(&mut rt, "home-confirm");
        assert_eq!(
            link.take_commands(),
            [HostCommand::SaveState(2), HostCommand::SaveState(1)]
        );
    }

    #[test]
    fn save_page_sends_slot_commands_and_back_returns_to_the_main_page() {
        let (link, mut rt) = window();
        press(&mut rt, Key::Escape);
        rt.click("home-page-save");
        rt.frame(1.0 / 60.0);
        rt.click("home-save-2");
        rt.frame(1.0 / 60.0);
        rt.click("home-back");
        rt.frame(1.0 / 60.0);
        assert!(rt.find("home-page-controller").is_some());
        assert_eq!(
            link.take_commands(),
            [HostCommand::Pause(true), HostCommand::SaveState(2)]
        );
    }

    #[test]
    fn start_fresh_appears_with_save_states_and_sends_its_command() {
        let (link, mut rt) = window();
        press(&mut rt, Key::Escape);
        assert!(rt.find("home-fresh").is_none());
        press(&mut rt, Key::Escape);
        link.set_abilities(alchemii_runtime::desktop::host::Abilities {
            save_states: true,
            usb_sync: false,
        });
        press(&mut rt, Key::Escape);
        click(&mut rt, "home-page-save");
        click(&mut rt, "home-fresh");
        click(&mut rt, "home-confirm");
        assert_eq!(
            link.take_commands(),
            [
                HostCommand::Pause(true),
                HostCommand::Pause(false),
                HostCommand::Pause(true),
                HostCommand::StartFresh,
                HostCommand::Pause(false)
            ]
        );
    }

    #[test]
    fn a_recording_shows_its_time_and_stops_from_home() {
        let (link, mut rt) = window();
        press(&mut rt, Key::Escape);
        assert!(rt.find("recording").is_none());
        assert!(rt.find("home-stop-recording").is_none());
        press(&mut rt, Key::Escape);
        link.set_recording(Some(83));
        crate::design::settle(&mut rt);
        assert_eq!(text_under(&rt, "recording"), "REC 1:23");
        press(&mut rt, Key::Escape);
        link.take_commands();
        click(&mut rt, "home-stop-recording");
        assert_eq!(link.take_commands(), [HostCommand::StopRecording]);
        link.set_recording(None);
        crate::design::settle(&mut rt);
        assert!(rt.find("recording").is_none());
        assert!(rt.find("home-stop-recording").is_none());
    }

    #[test]
    fn wii_menu_keeps_the_game_paused_and_requests_a_saved_exit() {
        let (link, mut rt) = window();
        press(&mut rt, Key::Escape);
        assert_eq!(link.take_commands(), vec![HostCommand::Pause(true)]);

        // Without save states the place in the game is lost: it asks.
        click(&mut rt, "home-menu");
        assert!(!rt.state.returning);
        click(&mut rt, "home-confirm");
        assert!(rt.state.returning);
        assert_eq!(link.take_commands(), vec![HostCommand::Menu]);
    }

    #[test]
    fn home_uses_shared_settings_pages_and_saves_to_the_session_files() {
        use serde_json::json;
        let (link, mut rt, dir) = controllers_window("shared-settings", json!({"volume": 0.8}));
        link.set_picture_size([608, 456]);
        press(&mut rt, Key::Escape);
        click(&mut rt, "home-page-settings");
        click(&mut rt, "settings-sound");
        click(&mut rt, "setting-volume-next");
        click(&mut rt, "setting-mute");
        click(&mut rt, "settings-save");
        assert_eq!(saved(&dir)["volume"], json!(0.85));
        assert_eq!(saved(&dir)["mute"], true);
        click(&mut rt, "settings-sounds");
        navigate(&link, &mut rt, Navigate::Back);
        navigate(&link, &mut rt, Navigate::Back);
        click(&mut rt, "settings-display");
        assert!(text_under(&rt, "setting-scale").contains("608×456"));
        click(&mut rt, "setting-display_fit-next");
        click(&mut rt, "settings-save");
        let user =
            || alchemii_runtime::desktop::read_settings_file(&dir.join("settings.json")).unwrap();
        assert_eq!(
            user()["display_overrides"][0]["display"]["display_fit"],
            "whole"
        );
        click(&mut rt, "setting-display_scope-next");
        click(&mut rt, "setting-display_filter-next");
        click(&mut rt, "settings-save");
        assert_eq!(user()["display_filter"], "nearest");
        navigate(&link, &mut rt, Navigate::Back);
        click(&mut rt, "settings-overlay");
        click(&mut rt, "setting-overlay_shown-next");
        click(&mut rt, "settings-save");
        assert!(rt.state.overlay.shown);
        assert_eq!(user()["overlay"]["shown"], true);
        navigate(&link, &mut rt, Navigate::Back);
        click(&mut rt, "settings-disc");
        click(&mut rt, "setting-game_memory-next");
        click(&mut rt, "settings-save");
        assert_eq!(saved(&dir)["disc_cache_mib"], 0);
        navigate(&link, &mut rt, Navigate::Back);
        click(&mut rt, "settings-controls");
        assert!(rt.find("port-remote-1").is_some());
        navigate(&link, &mut rt, Navigate::Back);
        assert!(rt.find("settings-display").is_some());
        navigate(&link, &mut rt, Navigate::Back);
        assert!(rt.find("home-page-settings").is_some());
        assert_eq!(
            link.take_commands(),
            [
                HostCommand::Pause(true),
                HostCommand::ReloadSettings,
                HostCommand::ReloadSettings,
                HostCommand::ReloadSettings,
                HostCommand::ReloadSettings
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_pad_reaches_the_shared_home_settings_pages() {
        use Navigate::{Back, Down, Right, Select};
        use settings::Page;
        let (link, mut rt, dir) = controllers_window("shared-settings-pad", serde_json::json!({}));
        for (steps, expected) in [
            (&[][..], Page::Display),
            (&[Right][..], Page::Sound),
            (&[Right, Right][..], Page::Overlay),
            (&[Right, Right, Right][..], Page::Disc),
            (&[Down][..], Page::Controls),
            (&[Down, Right][..], Page::Phone),
        ] {
            link.event(HostEvent::Home);
            rt.frame(1. / 60.);
            // The first press shows the focus on Wii Menu; Settings is the third tile below.
            for step in [Down, Down, Right, Right] {
                navigate(&link, &mut rt, step);
            }
            navigate(&link, &mut rt, Select);
            // A hidden focus is placed on the first target before it moves.
            if rt.state.focus.focused().is_none() {
                navigate(&link, &mut rt, Down);
            }
            for &step in steps {
                navigate(&link, &mut rt, step);
            }
            navigate(&link, &mut rt, Select);
            assert_eq!(
                rt.state.settings.as_ref().map(|settings| settings.page),
                Some(expected)
            );
            for _ in 0..3 {
                navigate(&link, &mut rt, Back);
            }
            assert!(!home_open(&rt));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Design captures of the HOME screen's pages and the stats overlay (see `design.rs`).
    #[test]
    #[ignore]
    fn design_home() {
        let Some(dir) = crate::design::dir() else {
            return;
        };
        let link = Arc::new(HostLink::new("Test game"));
        let overlay = Overlay {
            shown: true,
            ..Overlay::default()
        };
        let (app, _) = app(link.clone(), overlay, None);
        let mut rt = app.headless_runtime((1280.0, 800.0), Env::new(false, 1.0));
        rt.frame(0.0);
        if std::env::var_os("ALCHEMII_MOTION").is_some() {
            crate::design::settle(&mut rt);
            press(&mut rt, Key::Escape);
            crate::design::sequence(&mut rt, &dir, "home-in");
            press(&mut rt, Key::Escape);
            crate::design::sequence(&mut rt, &dir, "home-out");
            return;
        }
        link.set_motion(alchemii_runtime::desktop::host::MotionSettings {
            extensions: [Some(false); 4],
            strength: 10,
        });
        crate::design::capture(&mut rt, &dir, "game-stats");
        press(&mut rt, Key::Escape);
        crate::design::capture(&mut rt, &dir, "home-overlay");
        for (theme, look) in crate::design::LOOKS {
            crate::theme::choose(look.0, look.1).unwrap();
            press(&mut rt, Key::Escape);
            crate::design::capture(&mut rt, &dir, &format!("{theme}-stats"));
            press(&mut rt, Key::Escape);
            crate::design::capture(&mut rt, &dir, &format!("{theme}-overlay"));
        }
        crate::theme::choose(Default::default(), Default::default()).unwrap();
        for (key, name) in [
            ("home-page-save", "home-overlay-save"),
            ("home-page-controller", "home-overlay-controller"),
            ("home-page-settings", "home-overlay-settings"),
        ] {
            rt.click(key);
            crate::design::capture(&mut rt, &dir, name);
            rt.click(if key == "home-page-settings" {
                "settings-menu"
            } else {
                "home-back"
            });
            rt.frame(1.0 / 60.0);
        }
    }

    /// A phone's pointer and its D-pad move the same ring; the one used last leads.
    #[test]
    fn a_phone_points_and_steps_through_home() {
        let (link, mut rt) = window();
        link.event(HostEvent::Home);
        rt.frame(1.0 / 60.0);
        link.take_commands();
        let point = |rt: &mut Runtime<Game>, at: Option<[f32; 2]>| {
            link.event(HostEvent::Point(at));
            rt.frame(1.0 / 60.0);
            rt.state.focus.focused()
        };
        let (w, h) = rt.state.focus.size.get();
        let middle = |rt: &Runtime<Game>, key: &str| {
            let [x, y, width, height] = rt.state.focus.rect(key).unwrap();
            Some([(x + width / 2.) / w, (y + height / 2.) / h])
        };
        // Where it points as HOME opens chooses nothing, nor does a hand's unrest.
        assert_eq!(point(&mut rt, Some([0.5, 0.5])), None);
        assert_eq!(point(&mut rt, Some([0.52, 0.5])), None);
        let reset = middle(&rt, "home-reset");
        assert_eq!(point(&mut rt, reset).as_deref(), Some("home-reset"));
        navigate(&link, &mut rt, Navigate::Left);
        assert_eq!(rt.state.focus.focused().as_deref(), Some("home-menu"));
        // The phone shakes a little under the thumb.
        let [x, y] = reset.unwrap();
        assert_eq!(
            point(&mut rt, Some([x + 0.03, y])).as_deref(),
            Some("home-menu")
        );
        let save = middle(&rt, "home-page-save");
        assert_eq!(point(&mut rt, save).as_deref(), Some("home-page-save"));
        // A chooses nothing beside the controls, and the control pointed at otherwise.
        assert_eq!(point(&mut rt, None), None);
        navigate(&link, &mut rt, Navigate::Select);
        assert_eq!(rt.state.focus.focused(), None);
        point(&mut rt, reset);
        navigate(&link, &mut rt, Navigate::Select);
        assert!(crate::home_screen::asking(&rt.state));
        // B goes back whatever leads.
        navigate(&link, &mut rt, Navigate::Back);
        navigate(&link, &mut rt, Navigate::Back);
        assert!(rt.state.home.is_none());
        assert_eq!(link.take_commands(), [HostCommand::Pause(false)]);
        // Closed, it points at nothing.
        point(&mut rt, reset);
        assert!(rt.state.home.is_none() && link.take_commands().is_empty());
    }

    #[test]
    fn a_first_a_press_only_shows_the_focus() {
        let (link, mut rt) = window();
        link.event(HostEvent::Home);
        rt.frame(1.0 / 60.0);
        navigate(&link, &mut rt, Navigate::Select);
        assert_eq!(rt.state.focus.focused().as_deref(), Some("home-menu"));
        assert_eq!(link.take_commands(), [HostCommand::Pause(true)]);
    }

    #[test]
    fn save_slots_show_their_time_and_load_only_what_is_saved() {
        let (link, mut rt) = window();
        link.set_abilities(alchemii_runtime::desktop::host::Abilities {
            save_states: true,
            usb_sync: false,
        });
        link.set_slots(vec![Some(86_400_000), None, None]);
        press(&mut rt, Key::Escape);
        click(&mut rt, "home-page-save");
        let when = text_under(&rt, "home-when-1");
        assert!(
            when.starts_with("Jan 1") || when.starts_with("Jan 2"),
            "{when}"
        );
        assert_eq!(text_under(&rt, "home-when-2"), "Empty");
        assert!(rt.find("home-load-2").is_none());
        link.take_commands();
        click(&mut rt, "home-load-1");
        assert_eq!(link.take_commands(), [HostCommand::LoadState(1)]);
    }

    #[test]
    fn quick_controls_step_and_save_without_the_settings_pages() {
        use serde_json::json;
        let (link, mut rt, dir) = controllers_window("quick", json!({"volume": 0.8, "mute": true}));
        press(&mut rt, Key::Escape);
        assert!(text_under(&rt, "quick-volume").contains("Muted"));
        click(&mut rt, "quick-volume-next");
        assert_eq!(saved(&dir)["volume"], json!(0.85));
        assert_ne!(saved(&dir)["mute"], true);
        click(&mut rt, "quick-size-next");
        let user = alchemii_runtime::desktop::read_settings_file(&dir.join("settings.json"));
        assert_eq!(
            user.unwrap()["display_overrides"][0]["display"]["display_fit"],
            "whole"
        );
        // Left and right step the focused control: down to the tiles, down to the volume.
        for step in [Navigate::Down, Navigate::Down, Navigate::Down] {
            navigate(&link, &mut rt, step);
        }
        assert_eq!(rt.state.focus.focused().as_deref(), Some("quick-volume"));
        navigate(&link, &mut rt, Navigate::Left);
        assert_eq!(saved(&dir)["volume"], json!(0.8));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_player_card_opens_its_controller_and_back_returns_to_home() {
        let (_link, mut rt, dir) = controllers_window("player", serde_json::json!({}));
        press(&mut rt, Key::Escape);
        assert!(text_under(&rt, "home-player-1").contains("DualSense"));
        click(&mut rt, "home-player-1");
        let page = rt.state.settings.as_ref().map(|settings| settings.page);
        assert!(matches!(page, Some(settings::Page::Port(_))), "{page:?}");
        press(&mut rt, Key::Escape);
        assert!(rt.state.settings.is_none());
        assert!(rt.find("home-player-1").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Design captures of the HOME menu over a made-up game, in light and dark (see
    /// `design.rs`); `ALCHEMII_SHAPE` picks one shape.
    #[test]
    #[ignore]
    fn design_home_menu() {
        use crate::theme::{Accent, Appearance};
        let Some(dir) = crate::design::dir() else {
            return;
        };
        let only = std::env::var("ALCHEMII_SHAPE").ok();
        for (shape, w, h) in crate::design::SHAPES {
            if only.as_deref().is_some_and(|only| only != shape) {
                continue;
            }
            let (link, mut rt, scratch) =
                controllers_window(&format!("menu-{shape}"), serde_json::json!({}));
            link.set_picture_size([608, 456]);
            link.set_abilities(alchemii_runtime::desktop::host::Abilities {
                save_states: true,
                usb_sync: false,
            });
            link.set_slots(vec![Some(1_797_000_000_000), Some(1_796_900_000_000), None]);
            let mut status = link.controllers().unwrap();
            status.real_remotes[0] = true;
            for name in ["Xbox Wireless Controller", "Pro Controller"] {
                status.gamepads.push(Some(alchemii_gui::ports::Gamepad {
                    name: name.into(),
                    guid: name.into(),
                    motion: false,
                }));
            }
            link.set_controllers(status);
            PICTURE.set(Some(scene(960, (960. * h / w) as usize, 0.1)));
            rt.set_viewport((w, h), 2.);
            for (look, appearance) in [("light", Appearance::Light), ("dark", Appearance::Dark)] {
                crate::theme::choose(appearance, Accent::Blue).unwrap();
                press(&mut rt, Key::Escape);
                rt.state.home.as_mut().unwrap().pictures = vec![Some(scene(320, 240, 0.8))];
                let shot = |rt: &mut Runtime<Game>, page: &str| {
                    rt.pointer_leave();
                    crate::design::capture(rt, &dir, &format!("menu-{page}-{shape}-{look}"));
                };
                shot(&mut rt, "main");
                // The first arrow only shows where the focus is.
                rt.state.focus.put(Some("home-page-save"));
                press(&mut rt, Key::Right);
                crate::design::capture(&mut rt, &dir, &format!("menu-focus-{shape}-{look}"));
                rt.state.focus.hide();
                click(&mut rt, "home-reset");
                shot(&mut rt, "ask");
                click(&mut rt, "home-cancel");
                click(&mut rt, "home-page-save");
                shot(&mut rt, "save");
                click(&mut rt, "home-back");
                click(&mut rt, "home-page-controller");
                shot(&mut rt, "controller");
                click(&mut rt, "home-controllers");
                shot(&mut rt, "cards");
                click(&mut rt, "settings-back");
                click(&mut rt, "home-back");
                click(&mut rt, "home-page-settings");
                shot(&mut rt, "settings");
                click(&mut rt, "settings-display");
                shot(&mut rt, "display");
                press(&mut rt, Key::Home);
            }
            PICTURE.set(None);
            crate::theme::choose(Default::default(), Default::default()).unwrap();
            let _ = std::fs::remove_dir_all(scratch);
        }
    }

    /// Every screen over a game (see `screens.rs`).
    pub(crate) fn tour(visit: &mut impl crate::screens::Visit) {
        use alchemii_gui::calibration::{CalibrationScreen, CalibrationStage, CalibrationState};
        let (link, mut rt, scratch) = controllers_window("tour", serde_json::json!({}));
        PICTURE.set(Some(scene(960, 600, 0.1)));
        rt.state.overlay.shown = true;
        for (corner, name) in [
            (crate::overlay::Corner::TopLeft, "stats"),
            (crate::overlay::Corner::BottomRight, "stats-low"),
        ] {
            rt.state.overlay.corner = corner;
            rt.invalidate();
            visit.see(&mut rt, name);
        }
        rt.state.overlay.corner = crate::overlay::Corner::TopRight;
        link.set_recording(Some(83));
        crate::design::settle(&mut rt);
        visit.see(&mut rt, "stats-recording");
        link.set_recording(None);
        crate::design::settle(&mut rt);
        rt.state.overlay.shown = false;
        rt.invalidate();
        click(&mut rt, "title-menu");
        visit.see(&mut rt, "title-game-open");
        press(&mut rt, Key::Escape);
        rt.state.place = Some(Place::WiiMenu);
        rt.invalidate();
        crate::design::settle(&mut rt);
        click(&mut rt, "title-menu");
        crate::design::settle(&mut rt);
        visit.see(&mut rt, "wii-menu-open");
        press(&mut rt, Key::Escape);
        press(&mut rt, Key::Escape);
        visit.see(&mut rt, "wii-menu-home");
        press(&mut rt, Key::Escape);
        rt.state.place = None;
        rt.invalidate();
        link.set_picture_size([608, 456]);
        link.set_calibration(CalibrationState {
            available: true,
            auto_available: true,
            screen: None,
        });
        press(&mut rt, Key::Escape);
        visit.see(&mut rt, "home-menu-plain");
        click(&mut rt, "home-page-save");
        visit.see(&mut rt, "home-save-plain");
        press(&mut rt, Key::Home);
        link.set_abilities(alchemii_runtime::desktop::host::Abilities {
            save_states: true,
            usb_sync: false,
        });
        link.set_slots(vec![Some(1_797_000_000_000), Some(1_796_900_000_000), None]);
        let mut status = link.controllers().unwrap();
        status.real_remotes[0] = true;
        for name in ["Xbox Wireless Controller", "Pro Controller"] {
            status.gamepads.push(Some(alchemii_gui::ports::Gamepad {
                name: name.into(),
                guid: name.into(),
                motion: false,
            }));
        }
        link.set_controllers(status);
        press(&mut rt, Key::Escape);
        rt.state.home.as_mut().unwrap().pictures = vec![Some(scene(320, 240, 0.8))];
        visit.see(&mut rt, "home-menu");
        link.set_recording(Some(83));
        crate::design::settle(&mut rt);
        visit.see(&mut rt, "home-menu-recording");
        link.set_recording(None);
        crate::design::settle(&mut rt);
        rt.state.focus.show("home-page-controller");
        visit.see(&mut rt, "home-menu-focus");
        rt.state.focus.hide();
        click(&mut rt, "home-reset");
        visit.see(&mut rt, "home-ask-reset");
        click(&mut rt, "home-cancel");
        click(&mut rt, "home-page-save");
        visit.see(&mut rt, "home-save");
        click(&mut rt, "home-save-1");
        visit.see(&mut rt, "home-ask-replace");
        click(&mut rt, "home-cancel");
        rt.state.status = "Saved to slot 1.".into();
        rt.invalidate();
        visit.see(&mut rt, "home-status");
        rt.state.status.clear();
        click(&mut rt, "home-back");
        click(&mut rt, "home-page-controller");
        visit.see(&mut rt, "home-controller");
        click(&mut rt, "home-controllers");
        visit.see(&mut rt, "home-cards");
        // The Remote a real one plays offers its own accessories; the others do not.
        let mut offered = 0;
        for port in 1..=4 {
            click(&mut rt, &format!("port-remote-{port}"));
            if rt.find("port-own-accessory").is_some() {
                offered += 1;
                visit.see(&mut rt, "home-port-real");
                click(&mut rt, "port-own-accessory");
                assert!(rt.find("port-extension").is_none());
                assert!(rt.find("port-motion-plus").is_none());
                visit.see(&mut rt, "home-port-own-accessory");
                click(&mut rt, "port-own-accessory");
                assert!(rt.find("port-extension").is_some());
                assert!(rt.find("port-motion-plus").is_some());
            }
            click(&mut rt, "settings-back");
        }
        assert_eq!(offered, 1);
        click(&mut rt, "settings-back");
        click(&mut rt, "home-back");
        click(&mut rt, "home-page-settings");
        visit.see(&mut rt, "home-settings");
        for page in ["display", "sound", "overlay", "phone", "disc"] {
            click(&mut rt, &format!("settings-{page}"));
            visit.see(&mut rt, &format!("home-settings-{page}"));
            click(&mut rt, "settings-back");
        }
        press(&mut rt, Key::Home);
        for (stage, automatic, prompt, status, target) in [
            (
                CalibrationStage::Sampling,
                false,
                "Move the game's cursor onto the mark, then click.",
                "Point 1 of 2",
                Some([0.25, 0.25]),
            ),
            (
                CalibrationStage::Preview,
                true,
                "Try moving the pointer. Save this if it feels right.",
                "",
                None,
            ),
            (
                CalibrationStage::MarkReady,
                true,
                "Click the tip of the game's cursor on the picture.",
                "",
                None,
            ),
            (
                CalibrationStage::Saved,
                true,
                "Pointer calibrated.",
                "",
                None,
            ),
            (
                CalibrationStage::Failed,
                true,
                "The cursor did not match the held-out positions.",
                "",
                None,
            ),
        ] {
            link.set_calibration(CalibrationState {
                available: true,
                auto_available: true,
                screen: Some(CalibrationScreen {
                    stage,
                    prompt: prompt.into(),
                    status: status.into(),
                    target,
                    automatic,
                    markable: stage == CalibrationStage::Failed,
                    picture: [0., 0., 1280., 800.],
                    mark: None,
                }),
            });
            rt.frame(1. / 60.);
            visit.see(&mut rt, &format!("calibrate-{stage:?}").to_lowercase());
        }
        PICTURE.set(None);
        let _ = std::fs::remove_dir_all(scratch);
    }

    /// What the session says shows over the game for a while, and HOME takes it over.
    #[test]
    fn a_line_from_the_session_shows_over_the_game() {
        let dir = crate::design::dir();
        let (link, mut rt) = window();
        PICTURE.set(Some(scene(960, 720, 0.2)));
        let lines = [
            ("resumed", "Resumed where you left off."),
            ("newer", alchemii_runtime::desktop::states::NEWER_KEPT),
            ("fresh", alchemii_runtime::desktop::states::STARTED_FRESH),
        ];
        for (shape, w, h) in crate::design::SHAPES
            .into_iter()
            .chain([("least", 320., 240.)])
        {
            rt.set_viewport((w, h), 1.);
            for (name, line) in lines {
                link.event(HostEvent::Status(line.into()));
                rt.frame(1. / 60.);
                crate::design::settle(&mut rt);
                let shown = text_under(&rt, "notice").replace('\n', " ");
                assert_eq!(shown.split_whitespace().collect::<Vec<_>>().join(" "), line);
                let [x, y, box_w, box_h] = rt
                    .elements()
                    .iter()
                    .find(|e| e.key.as_deref() == Some("notice-box"))
                    .unwrap()
                    .rect;
                assert!(
                    x >= 0. && y >= 0. && x + box_w <= w && y + box_h <= h,
                    "{name} at {shape}: {x} {y} {box_w} {box_h}"
                );
                // The Wii Menu's "Press A" ends at 87% of the picture's height.
                assert!(
                    y >= 0.87 * h || box_h > 0.1 * h,
                    "{name} at {shape}: {y} {box_h} of {h}"
                );
                if let Some(dir) = &dir {
                    crate::design::capture(&mut rt, dir, &format!("notice-{name}-{shape}"));
                }
            }
        }
        PICTURE.set(None);
        press(&mut rt, Key::Home);
        crate::design::settle(&mut rt);
        assert_eq!(text_under(&rt, "notice"), "");
        assert!(text_under(&rt, "home-status").contains("started fresh"));
    }

    /// The HOME screen's pages inside every window shape; with `ALCHEMII_DESIGN=<dir>` they are
    /// drawn there too.
    #[test]
    fn every_home_page_fits_every_window_shape() {
        let dir = crate::design::dir();
        for (name, w, h) in crate::design::SHAPES {
            let (link, mut rt, scratch) = controllers_window(name, serde_json::json!({}));
            link.set_picture_size([608, 456]);
            rt.set_viewport((w, h), 1.);
            press(&mut rt, Key::Escape);
            for page in ["main", "save", "controller", "settings"] {
                if page != "main" {
                    rt.click(&format!("home-page-{page}"));
                }
                rt.pointer_leave();
                crate::design::settle(&mut rt);
                crate::design::buttons_fit(&rt, w, h, &format!("HOME {page} at {name}"));
                if let Some(dir) = &dir
                    && matches!(name, "4x3" | "16x9" | "phone")
                {
                    crate::design::capture(&mut rt, dir, &format!("home-{page}-{name}"));
                }
                if page != "main" {
                    rt.click(if page == "settings" {
                        "settings-menu"
                    } else {
                        "home-back"
                    });
                    rt.frame(1. / 60.);
                }
            }
            for page in ["display", "sound", "overlay", "phone", "disc", "controls"] {
                click(&mut rt, "home-page-settings");
                click(&mut rt, &format!("settings-{page}"));
                crate::design::settle(&mut rt);
                crate::design::buttons_fit(&rt, w, h, &format!("HOME {page} at {name}"));
                if let Some(dir) = &dir
                    && matches!(name, "4x3" | "16x9" | "phone")
                {
                    crate::design::capture(&mut rt, dir, &format!("home-settings-{page}-{name}"));
                }
                click(&mut rt, "settings-back");
                click(&mut rt, "settings-menu");
            }
            let _ = std::fs::remove_dir_all(scratch);
        }
    }

    /// It applies to the running game at once, and GameCube games have no such menu.
    #[test]
    fn the_home_menu_is_chosen_in_a_wii_games_title_bar() {
        let (link, mut rt, dir) = controllers_window("wii-home-button", serde_json::json!({}));
        crate::design::settle(&mut rt);
        click(&mut rt, "title-menu");
        assert!(rt.find("title-home-alchemii").is_none());
        click(&mut rt, "title-guest-wii");
        assert_eq!(saved(&dir)["home_button"], "game");
        assert_eq!(link.take_commands(), [HostCommand::ReloadControllers]);
        click(&mut rt, "title-guest-alchemii");
        assert!(saved(&dir).get("home_button").is_none());
        let _ = std::fs::remove_dir_all(dir);

        let (_link, mut rt, dir) = controllers_window_for_console(
            "gc-home-button",
            serde_json::json!({"home_button": "game"}),
            false,
        );
        rt.invalidate();
        rt.frame(1. / 60.);
        assert!(rt.find("title-menu").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A game window whose session publishes its controllers: one DualSense, and settings
    /// files in a scratch folder with `config` as the controller settings.
    fn controllers_window(
        name: &str,
        config: serde_json::Value,
    ) -> (Arc<HostLink>, Runtime<Game>, std::path::PathBuf) {
        controllers_window_for_console(name, config, true)
    }

    fn controllers_window_for_console(
        name: &str,
        config: serde_json::Value,
        is_wii: bool,
    ) -> (Arc<HostLink>, Runtime<Game>, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("alchemii-ingame-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
        let (link, rt) = window();
        link.set_controllers(alchemii_runtime::desktop::host::ControllerStatus {
            config: Some(dir.join("config.json")),
            user_settings: Some(dir.join("settings.json")),
            gamepads: vec![Some(alchemii_gui::ports::Gamepad {
                name: "DualSense Wireless Controller".into(),
                guid: "g".into(),
                motion: true,
            })],
            ..Default::default()
        });
        let surface = alchemii_gui::display::Surface {
            vsync_on: true,
            vsync_off: true,
        };
        link.set_settings_context(alchemii_runtime::desktop::host::SettingsContext {
            user: dir.join("settings.json"),
            config: dir.join("config.json"),
            legacy: dir.join("config.json"),
            explicit_config: None,
            identity: Some(alchemii_gui::display::Identity {
                disc_id: "TEST01".into(),
                disc_number: 0,
                revision: 0,
            }),
            flags: Default::default(),
            capabilities: alchemii_gui::display::Capabilities {
                upscaler: alchemii_gui::display::Upscaler::Fsr1,
                gpu: Some(alchemii_gui::display::Gpu {
                    max_texture_size: 8192,
                    samples: vec![1, 4],
                    anisotropy: true,
                    surface: surface.clone(),
                }),
                software: surface,
            },
            storage: dir.clone(),
            volume_override: None,
            mute_override: false,
            disc_memory_override: false,
            startup_vsync: true,
            is_wii,
        });
        (link, rt, dir)
    }

    /// Moves the pointer up to the title bar, which shows its menu over a running game.
    fn to_title(rt: &mut Runtime<Game>) {
        rt.pointer_move(500., 40.);
        rt.frame(1. / 60.);
    }

    fn click(rt: &mut Runtime<Game>, key: &str) {
        assert!(rt.find(key).is_some(), "{key} is not shown");
        if key == "title-menu" {
            to_title(rt);
        }
        rt.click(key);
        rt.frame(1.0 / 60.0);
    }

    fn navigate(link: &HostLink, rt: &mut Runtime<Game>, step: Navigate) {
        link.event(HostEvent::Navigate(step));
        rt.frame(1.0 / 60.0);
    }

    /// The text drawn inside the element keyed `key`.
    fn text_under(rt: &Runtime<Game>, key: &str) -> String {
        let elements = rt.elements();
        let Some(path) = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .map(|e| e.path.clone())
        else {
            return String::new();
        };
        elements
            .iter()
            .filter(|e| e.path.starts_with(&path) && !e.exiting)
            .filter_map(|e| e.text.clone())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn saved(dir: &std::path::Path) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(dir.join("config.json")).unwrap()).unwrap()
    }

    #[test]
    fn home_saves_motion_plus_for_next_launch_and_keeps_launch_overrides_out_of_settings() {
        let (link, mut rt, dir) = controllers_window(
            "motion-plus",
            serde_json::json!({"controller_ports": {"motion_plus": [true, false]}}),
        );
        let mut status = link.controllers().unwrap();
        status.motion_plus_override[1] = true;
        link.set_controllers(status);
        press(&mut rt, Key::Escape);
        click(&mut rt, "home-page-controller");
        click(&mut rt, "home-controllers");
        assert!(text_under(&rt, "port-remote-1").contains("MotionPlus"));
        assert!(text_under(&rt, "port-remote-2").contains("MotionPlus"));
        click(&mut rt, "port-remote-1");
        assert!(text_under(&rt, "port-motion-plus").contains("On"));
        assert!(
            rt.elements()
                .iter()
                .any(|el| el.text.as_deref() == Some("Next launch"))
        );
        click(&mut rt, "port-motion-plus");
        navigate(&link, &mut rt, Navigate::Back);
        click(&mut rt, "port-remote-2");
        assert!(text_under(&rt, "port-motion-plus").contains("On"));
        assert!(rt.find("port-motion-plus-next").is_none());
        assert!(
            rt.elements()
                .iter()
                .any(|el| el.text.as_deref() == Some("Locked by the command line"))
        );
        click(&mut rt, "port-extension");
        click(&mut rt, "settings-save");
        let config = saved(&dir);
        let ports = alchemii_gui::ports::Ports::read(&config);
        assert_eq!(ports.motion_plus, [false; 4]);
        assert_ne!(ports.extension[1], alchemii_gui::ports::Extension::Game);
        assert_eq!(
            link.take_commands(),
            [HostCommand::Pause(true), HostCommand::ReloadControllers]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn home_reaches_every_controller_page_and_a_save_applies_to_the_running_game() {
        let (link, mut rt, dir) = controllers_window("save", serde_json::json!({}));
        press(&mut rt, Key::Escape);
        click(&mut rt, "home-page-controller");
        for key in ["home-controllers", "home-remote-options", "home-phone"] {
            assert!(rt.find(key).is_some(), "{key} on HOME's controller page");
        }
        // The Controllers screen: the eight cards and the pages behind them.
        click(&mut rt, "home-controllers");
        for key in [
            "port-remote-1",
            "port-remote-4",
            "port-gamecube-1",
            "port-gamecube-4",
            "controls-pad",
            "controls-keys",
            "controls-remotes",
            "settings-controllers",
            "settings-note",
        ] {
            assert!(rt.find(key).is_some(), "{key} on the Controllers screen");
        }
        assert!(text_under(&rt, "settings-note").contains("apply to this game now"));
        // Remote 2 picks the keyboard; Save writes it and asks the session to apply it.
        click(&mut rt, "port-remote-2");
        let keyboard = {
            let settings = rt.state.settings.as_ref().unwrap();
            crate::ports::choices(
                alchemii_gui::ports::Port::all().nth(1).unwrap(),
                &settings.controls,
                &settings.sources,
                &settings.dsu,
                &settings.status,
            )
            .iter()
            .position(|choice| choice.source == alchemii_gui::ports::Source::Keyboard)
            .unwrap()
        };
        click(&mut rt, &format!("port-source-{keyboard}"));
        assert_eq!(link.take_commands(), [HostCommand::Pause(true)]);
        click(&mut rt, "settings-save");
        assert_eq!(saved(&dir)["controller_ports"]["remote"][1], "keyboard");
        assert_eq!(link.take_commands(), [HostCommand::ReloadControllers]);
        link.event(HostEvent::Status("Controller settings applied.".into()));
        rt.frame(1.0 / 60.0);
        assert!(text_under(&rt, "home-settings-status").contains("applied"));
        // Every other Remote option is a page away: its rows.
        click(&mut rt, "controls-remotes");
        for key in [
            "setting-real_remotes",
            "setting-remote_orientation",
            "setting-swing_strength",
        ] {
            assert!(rt.find(key).is_some(), "{key} on Remote options");
        }
        // Back walks up to the cards, then to HOME's controller page, still paused.
        navigate(&link, &mut rt, Navigate::Back);
        assert!(rt.find("port-remote-1").is_some());
        navigate(&link, &mut rt, Navigate::Back);
        assert!(rt.state.settings.is_none());
        assert!(rt.find("home-controllers").is_some());
        assert!(home_open(&rt));
        click(&mut rt, "home-remote-options");
        assert!(rt.state.settings.is_some(), "Remote options opens");
        press(&mut rt, Key::Escape);
        assert!(rt.state.settings.is_none(), "back to HOME, where it opened");
        // The phone page has no page above it here.
        click(&mut rt, "home-phone");
        assert!(rt.find("phone-status").is_some());
        press(&mut rt, Key::Escape);
        assert!(rt.state.settings.is_none(), "straight back to HOME");
        assert!(rt.find("home-phone").is_some());
        assert_eq!(link.take_commands(), []);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_phone_connects_from_home_and_its_pose_and_level_reach_the_session() {
        use crate::host::dsu::{DsuPose, scan::Plan};
        use alchemii_runtime::desktop::host::DsuCalibration;
        let (link, mut rt, dir) = controllers_window("phone", serde_json::json!({}));
        let port = crate::phone::tests::phone(1);
        rt.state.store.plan = Plan {
            addresses: vec![("127.0.0.1".into(), port)],
            ..Plan::default()
        };
        press(&mut rt, Key::Escape);
        // Once from HOME's Settings and once from Controller settings, and nowhere else.
        click(&mut rt, "home-page-settings");
        click(&mut rt, "settings-controls");
        assert!(rt.find("controls-phone").is_none());
        press(&mut rt, Key::Escape);
        click(&mut rt, "settings-phone");
        assert!(rt.find("phone-status").is_some());
        press(&mut rt, Key::Escape);
        assert!(rt.find("settings-phone").is_some(), "back to Settings");
        press(&mut rt, Key::Escape);
        click(&mut rt, "home-page-controller");
        click(&mut rt, "home-phone");
        crate::phone::tests::until(|| {
            rt.frame(1.0 / 60.0);
            rt.find("phone-found-0").is_some()
        });
        link.take_commands();
        click(&mut rt, "phone-found-0");
        rt.frame(1.0 / 60.0);
        // Saved where the session reads it, and applied to the running game.
        assert_eq!(link.take_commands(), [HostCommand::ReloadControllers]);
        let settings: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("settings.json")).unwrap()).unwrap();
        let row = &settings["dsu_servers"][0]["slots"][1];
        assert_eq!(
            (&row["enabled"], &row["auto"]),
            (&true.into(), &true.into())
        );
        assert!(rt.find("phone-level").is_some());
        click(&mut rt, "phone-pose");
        rt.frame(1.0 / 60.0);
        click(&mut rt, "phone-level");
        rt.frame(1.0 / 60.0);
        assert_eq!(
            link.take_commands(),
            [
                HostCommand::SetPose {
                    player: 0,
                    pose: DsuPose::Sideways
                },
                HostCommand::DsuCalibrate {
                    server: 0,
                    slot: 1,
                    action: DsuCalibration::MotionSign
                }
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_gamepad_walks_from_home_into_the_cards_and_back() {
        let (link, mut rt, dir) = controllers_window("pad", serde_json::json!({}));
        link.event(HostEvent::Home);
        rt.frame(1.0 / 60.0);
        // The focus shows on Wii Menu, then Save and load below it, then Controllers.
        for step in [Navigate::Down, Navigate::Down, Navigate::Right] {
            navigate(&link, &mut rt, step);
        }
        assert_eq!(
            rt.state.focus.focused().as_deref(),
            Some("home-page-controller")
        );
        navigate(&link, &mut rt, Navigate::Select);
        assert!(rt.find("home-controllers").is_some());
        navigate(&link, &mut rt, Navigate::Select);
        assert!(rt.find("port-remote-1").is_some());
        // A picks the focused card (the first): its source picker.
        navigate(&link, &mut rt, Navigate::Right);
        navigate(&link, &mut rt, Navigate::Select);
        let page = rt.state.settings.as_ref().map(|settings| settings.page);
        assert!(
            matches!(page, Some(settings::Page::Port(_))),
            "a card opened its picker: {page:?}"
        );
        navigate(&link, &mut rt, Navigate::Back);
        navigate(&link, &mut rt, Navigate::Back);
        assert!(rt.state.settings.is_none());
        assert!(home_open(&rt));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Design captures of HOME's controller pages over a game (see `design.rs`); settings
    /// files stay in a scratch folder.
    #[test]
    #[ignore]
    fn design_ingame_controllers() {
        let Some(dir) = crate::design::dir() else {
            return;
        };
        let (link, _, files) = controllers_window("design", serde_json::json!({}));
        let (app, _) = app(link.clone(), Overlay::default(), None);
        let mut rt = app.headless_runtime((1280.0, 800.0), Env::new(false, 1.0));
        rt.frame(0.0);
        press(&mut rt, Key::Escape);
        click(&mut rt, "home-page-controller");
        crate::design::capture(&mut rt, &dir, "ingame-controller-page");
        for (key, name) in [
            ("home-controllers", "ingame-controllers"),
            ("home-remote-options", "ingame-remote-options"),
            ("home-phone", "ingame-phone"),
        ] {
            click(&mut rt, key);
            crate::design::capture(&mut rt, &dir, name);
            rt.state.close_settings();
            rt.invalidate();
            rt.frame(1.0 / 60.0);
        }
        let _ = std::fs::remove_dir_all(files);
    }

    #[test]
    fn the_dsu_calibration_page_asks_the_session_to_calibrate() {
        use crate::host::dsu::{SlotConnectionState, SlotStatus};
        let (link, mut rt, dir) = controllers_window("calibrate", serde_json::json!({}));
        let mut status = link.controllers().unwrap();
        let slot = |n: u8| SlotStatus {
            slot: n,
            enabled: n == 0,
            state: SlotConnectionState::Receiving,
            battery: Default::default(),
            present: true,
            activity: Default::default(),
        };
        status.dsu = vec![crate::host::dsu::DsuServerStatus {
            host: "127.0.0.1".into(),
            port: 26760,
            resolved: None,
            receiving: true,
            error: None,
            slots: [slot(0), slot(1), slot(2), slot(3)],
        }];
        link.set_controllers(status);
        press(&mut rt, Key::Escape);
        assert!(rt.state.offers(Kind::Dsu(0, 0)));
        assert!(!rt.state.offers(Kind::Dsu(0, 1)));
        rt.state.open_settings(settings::Page::Controls);
        rt.state.open_panel(Kind::Dsu(0, 0));
        rt.frame(1.0 / 60.0);
        home_screen::navigate(&mut rt.state, Navigate::Back, &mut Tx::default());
        assert!(
            rt.state.settings.is_some(),
            "the panel closes back to the pages"
        );
        rt.state.open_panel(Kind::Dsu(0, 0));
        rt.state.panel_action(Action::MotionSign).unwrap();
        assert_eq!(
            link.take_commands(),
            [
                HostCommand::Pause(true),
                HostCommand::DsuCalibrate {
                    server: 0,
                    slot: 0,
                    action: DsuCalibration::MotionSign
                }
            ]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    fn overlay_drawn(rt: &Runtime<Game>) -> bool {
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("overlay") && !e.exiting)
    }

    #[test]
    fn f8_counts_taps_between_polls_and_ignores_repeat() {
        let (link, mut rt) = window();
        for _ in 0..2 {
            press(&mut rt, Key::Function(8));
            press(&mut rt, Key::Function(8));
            rt.key_up(KeyEvent {
                key: Key::Function(8),
                mods: Default::default(),
            });
        }
        rt.frame(1.0 / 60.0);
        let input = link.input();
        assert_eq!(input.sync_presses, 2);
        assert!(!input.keys.contains("f8"));
    }

    #[test]
    fn the_shortcut_shows_the_overlay_once_per_press_and_never_reaches_the_game() {
        let (link, mut rt) = window();
        assert!(!overlay_drawn(&rt));
        // A held key repeats; the overlay flips once.
        press(&mut rt, Key::Function(3));
        press(&mut rt, Key::Function(3));
        assert!(overlay_drawn(&rt));
        rt.key_up(KeyEvent {
            key: Key::Function(3),
            mods: Default::default(),
        });
        rt.frame(1.0 / 60.0);
        assert!(link.input().keys.is_empty());
        // The session's figures show once it has reported them.
        link.set_stats(alchemii_runtime::desktop::host::SessionStats {
            speed: 1.0,
            fields_per_second: 59.94,
            ..Default::default()
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.state.meter.lines(&rt.state.overlay.stats)[1..],
            ["VPS 59.9", "Speed 100 %"]
        );
        press(&mut rt, Key::Function(3));
        assert!(!overlay_drawn(&rt));
        // Under the HOME screen the shortcut does nothing.
        press(&mut rt, Key::Escape);
        press(&mut rt, Key::Function(3));
        assert!(!rt.state.overlay.shown);
    }
}
