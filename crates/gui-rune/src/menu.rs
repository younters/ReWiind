//! The home menu (docs/rune-gui-rust.md, slice 3): the owner's mock-up with games as tiles.
//!
//! Pages of tiles sized to the window ([`grid`]), recently played games first, page dots and side
//! arrows, the dock with the clock, Options, the message board and the games folders. The wheel,
//! a swipe, Page Up and Down and the shoulder buttons turn pages. A press launches a ready game.
//! A long press opens its page with play time, last played and game actions. The CLI owns the
//! library, builds and launches through [`Menu`].

mod channels;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod feel;
pub(crate) mod grid;
mod moving;
pub mod save_data;
mod setup;
pub mod title;
mod waiting;

use crate::art::{Art, Picture};
use crate::cue::{self, Cue};
use crate::focus::{self, target};
use crate::frame::{self, Frame};
use crate::glyph::Glyph;
#[cfg(not(target_arch = "wasm32"))]
use crate::handoff::{self, WindowFrame};
use crate::host::Navigate;
use crate::main_screen::{self, MainScreen, Titled as _, WiiMenu};
use crate::panels::{Action, Content, Kind, Panel};
use crate::pointer;
use crate::sound;
use crate::tokens::{self as ui, label, motion};
use crate::wheel::{self, Scroll};
use grid::Grid;
pub use moving::TilePicture;
use alchemii_ui_sound::Piece;
use rune::{
    AppSpec, Color as C, Cx, Drag, El, Image, ImageCache, Key, KeyEvent, Live, Phase, Tx, Waker, el,
};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One game on the menu.
#[derive(Clone, Default, PartialEq)]
pub struct Tile {
    /// Passed back to [`Menu::play`].
    pub key: String,
    pub name: String,
    /// Platform and game code, for the detail page.
    pub detail: String,
    /// 96 by 32 RGBA, when the disc's banner has a picture.
    pub banner: Option<Vec<u8>>,
    /// For a game without a banner picture.
    pub picture: Option<Arc<TilePicture>>,
    /// Seconds since the Unix epoch.
    pub last_played: Option<u64>,
    pub play_seconds: u64,
    /// Why Start can't run it (source missing and the like).
    pub unavailable: Option<String>,
    /// Not playable yet: building in the background (a spinner), or, with `unavailable`, its
    /// build failed (Retry builds it again).
    pub needs_build: bool,
    /// While building: the stage ("Compiling 37%"); empty says "Building…".
    pub status: String,
    /// While building: how far, 0 to 1, when known.
    pub progress: Option<f32>,
    /// An earlier place in the game is kept beside the one Start carries on from.
    pub kept_place: bool,
}

/// What the CLI reports on each poll (about ten times a second).
#[derive(Default)]
pub struct Poll {
    /// The tiles changed: call [`Menu::tiles`] again.
    pub changed: bool,
    /// A child owns gameplay input until it exits.
    pub running: bool,
    /// A game shows over the menu (the browser's, in its own frame).
    pub playing: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub game_window: GameWindow,
    /// A build or scan in progress, shown above the dock.
    pub busy: Option<String>,
    /// News for the message board (build finished, errors).
    pub messages: Vec<String>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default, Clone, Copy)]
pub enum GameWindow {
    #[default]
    Idle,
    Booting,
    /// Booting, and refused memory that the menu's window may have.
    Starving,
    Presented,
    /// The game has stopped, and may still be writing its saves and its place.
    Returning(Option<WindowFrame>),
    /// So has this one, but another game follows it.
    Switching(Option<WindowFrame>),
}

/// What went wrong with a game, for the player and for whoever looks into it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notice {
    /// What happened and what to do, in a sentence or two.
    pub text: String,
    /// Shown on request, line by line.
    pub details: Vec<String>,
    /// The same start may work now: offers it.
    pub again: bool,
}

/// A title the player started that is being built first (spec 03h section 5.5).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GettingReady {
    pub name: String,
    /// As in [`Tile::status`].
    pub stage: String,
    pub progress: Option<f32>,
}

/// The prefix of a tile key that starts its game fresh.
pub const FRESH: &str = "fresh:";

/// The prefix of a tile key that starts its game at the newest kept place (spec 06e section 5).
pub const EARLIER: &str = "earlier:";

/// The prefix of a tile key that starts its game fresh and records it (spec 06e section 9).
pub const RECORD: &str = "record:";

/// The CLI side of the menu: the library, builds and launches.
pub trait Menu: 'static {
    fn tiles(&mut self) -> Vec<Tile>;
    fn play(&mut self, key: &str) -> Result<(), String>;
    /// Adds game files (from the add-game tile or a drop on the window).
    fn add(&mut self, files: Vec<std::path::PathBuf>) -> Result<(), String>;
    /// Forgets a tile's game (and deletes its managed build).
    fn remove(&mut self, key: &str) -> Result<(), String>;
    /// Builds a ready tile's game again from scratch, in the background.
    fn rebuild(&mut self, key: &str) -> Result<(), String> {
        let _ = key;
        Err("Rebuild isn't available here.".into())
    }
    /// Whether a game's page offers Rebuild.
    fn rebuilds(&self) -> bool {
        false
    }
    /// Whether a game's page offers Start fresh: [`Menu::play`] with the key prefixed by
    /// [`FRESH`] starts without the resume state (spec 06e section 5).
    fn fresh_starts(&self) -> bool {
        false
    }
    /// Whether a game's page offers Record: [`Menu::play`] with the key prefixed by
    /// [`RECORD`]. Only in builds made for benchmarks.
    fn records(&self) -> bool {
        false
    }
    /// Why this game can't be recorded.
    fn check_record(&mut self, _key: &str) -> Result<(), String> {
        Ok(())
    }
    /// The file extensions [`Menu::add`] accepts.
    fn extensions(&self) -> &'static [&'static str];
    /// Opens the platform's own file picker instead of Rune's dialog (the browser's, whose
    /// files have no paths); its files arrive through the platform, and the next
    /// [`Menu::poll`] reports the change. False when the platform has none.
    fn pick(&mut self) -> bool {
        false
    }
    /// What the home page says while the library is empty.
    fn empty_text(&self) -> &'static str {
        "Choose the disc to add a game, or drop a game file here."
    }
    fn poll(&mut self) -> Poll;
    /// Starts reading the banner and sound of a tile's game, which arrive where this says, or
    /// never when it has none.
    fn title(&mut self, _key: &str) -> Option<std::sync::mpsc::Receiver<title::Title>> {
        None
    }
    /// Availability is cached, so building a view never starts platform work.
    fn offers(&self, _: Kind) -> bool {
        false
    }
    fn panel(&mut self, _: Kind) -> Result<Content, String> {
        Err("Page unavailable.".into())
    }
    fn panel_action(&mut self, _: Kind, _: Action) -> Result<String, String> {
        Err("Action unavailable.".into())
    }
    fn save_list(&mut self) -> Result<Option<save_data::List>, String> {
        Ok(None)
    }
    fn backup_save(&mut self, _: &str, _: &std::path::Path) -> Result<(), String> {
        Err("Save data is unavailable here.".into())
    }
    fn restore_save(&mut self, _: &str, _: &std::path::Path) -> Result<(), String> {
        Err("Save restore is unavailable here.".into())
    }
    fn delete_save(&mut self, _: &str) -> Result<(), String> {
        Err("Save deletion is unavailable here.".into())
    }
    fn undo_save(&mut self) -> Result<(), String> {
        Err("There is no change to undo.".into())
    }
    fn earlier_saves(&mut self) -> Result<Vec<save_data::EarlierCopy>, String> {
        Ok(Vec::new())
    }
    fn storage_dialog(&self) -> bool {
        false
    }
    fn storage_file(&mut self, _: bool, _: &std::path::Path) -> Result<(), String> {
        Err("Storage unavailable.".into())
    }
    /// Whether Wii games can open their own HOME Menu here (spec 06d section 5a).
    fn offers_guest_home(&self) -> bool {
        cfg!(not(target_arch = "wasm32"))
    }
    /// Whether the player's own Wii Menu can be the main screen here.
    fn offers_wii_menu(&self) -> bool {
        false
    }
    /// How far it is. Asked on every poll, so it only reports.
    fn wii_menu(&mut self) -> WiiMenu {
        WiiMenu::Unknown
    }
    /// Looks for the newest Wii Menu on this disc, or on the discs in this folder. With None it
    /// forgets what it found.
    fn find_wii_menu(&mut self, _: Option<std::path::PathBuf>) {}
    /// Installs and builds the one found, or builds the one that is installed.
    fn install_wii_menu(&mut self) -> Result<(), String> {
        Err("The Wii Menu can't be set up here.".into())
    }
    /// What the player waits for. It starts by itself once it is built. Asked on every poll.
    fn getting_ready(&self) -> Option<GettingReady> {
        None
    }
    /// Goes back to the main screen instead of waiting.
    fn stop_waiting(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// What starts with the app, in place of the home menu.
    fn start_first(&mut self) -> Option<String> {
        None
    }
    /// The player closed the main screen in its own window, and the app ends with it.
    fn over(&self) -> bool {
        false
    }
    /// Remembers which main screen the player wants.
    fn choose_main_screen(&mut self, _: MainScreen) -> Result<(), String> {
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn native_handoff(&self) -> bool {
        false
    }
    /// A game that could not start or go on, since the last call.
    #[cfg(not(target_arch = "wasm32"))]
    fn notice(&mut self) -> Option<Notice> {
        None
    }
    /// The system wants this process to end: asks a running game to end too. True once
    /// nothing is left to wait for.
    #[cfg(not(target_arch = "wasm32"))]
    fn close(&mut self) -> bool {
        true
    }
    /// The menu's window could not be made again after a game. True when the app starts afresh
    /// once this menu has closed.
    #[cfg(not(target_arch = "wasm32"))]
    fn restart(&mut self, reason: &str) -> bool {
        let _ = reason;
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn window_frame(&mut self, _: Option<WindowFrame>) {}
    #[cfg(not(target_arch = "wasm32"))]
    fn menu_presented(&mut self) {}
    /// The folders scanned for discs.
    fn folders(&self) -> Vec<String>;
    /// Whether games come from folders here, which the player adds and removes.
    fn has_folders(&self) -> bool {
        true
    }
    fn add_folder(&mut self, _: std::path::PathBuf) -> Result<(), String> {
        Err("Folders can't be added here.".into())
    }
    /// Stops looking in one of `folders`, by its place in the list.
    fn remove_folder(&mut self, _: usize) -> Result<(), String> {
        Err("Folders can't be removed here.".into())
    }
    #[doc(hidden)]
    fn running_settings(&self) -> Option<crate::settings::RunningSettings> {
        None
    }
    /// What the settings menu shows: preferences, the capability query, sound.
    fn settings(&mut self) -> Result<crate::settings::Data, String>;
    /// Saves display edits to the settings file (an absent key stays, a `None` removes it).
    fn save_display(&mut self, edits: &alchemii_gui::display::Edits) -> Result<(), String>;
    #[doc(hidden)]
    fn save_display_for(
        &mut self,
        edits: &alchemii_gui::display::Edits,
        _all_games: bool,
    ) -> Result<(), String> {
        self.save_display(edits)
    }
    /// Saves volume and mute to the configuration file.
    fn save_sound(&mut self, sound: crate::settings::Sound) -> Result<(), String>;
    /// Saves the in-game overlay's preferences to the settings file.
    fn save_overlay(&mut self, overlay: &crate::overlay::Overlay) -> Result<(), String>;
    /// Saves the disc settings to the configuration file.
    fn save_disc(&mut self, disc: crate::settings::Disc) -> Result<(), String>;
    /// Validates and saves the DSU servers to the settings file.
    fn save_dsu(&mut self, servers: &[crate::host::dsu::DsuServerConfig]) -> Result<(), String>;
    /// The saved DSU servers' live status, listening while the DSU pages show.
    fn dsu_status(&mut self) -> Vec<crate::host::dsu::DsuServerStatus> {
        Vec::new()
    }
    /// The DSU servers as they are now, where reconnecting can have changed them.
    fn dsu_servers(&mut self) -> Option<Vec<crate::host::dsu::DsuServerConfig>> {
        None
    }
    /// Where the phone page looks for phones.
    fn phone_plan(
        &mut self,
        servers: &[crate::host::dsu::DsuServerConfig],
    ) -> crate::host::dsu::scan::Plan {
        crate::phone::plan(servers)
    }
    /// The phone on this server and wire slot lies flat: learn which way up that is.
    fn level_phone(&mut self, _: usize, _: usize) -> Result<String, String> {
        Err("Phones can't be set up here.".into())
    }
    /// The DSU pages closed: stop listening.
    fn dsu_stop(&mut self) {}
    /// Gamepad navigation since the last call, or None without controller support (the menu
    /// then polls less often).
    /// The controller settings (the configuration file's bindings, slots and Remote keys);
    /// Err where the platform has none, which hides their pages.
    fn controls(&mut self) -> Result<alchemii_gui::controls::Controls, String> {
        Err("Controller settings are not available here.".into())
    }
    fn save_controls(&mut self, _: &alchemii_gui::controls::Controls) -> Result<(), String> {
        Err("Controller settings can't be saved here.".into())
    }
    /// The input sources connected now, for the Controllers screen's cards and pickers
    /// (spec 06d §5).
    fn sources(&mut self) -> crate::ports::Sources {
        crate::ports::Sources::default()
    }
    fn pads(&mut self) -> Option<Vec<Navigate>> {
        None
    }
    /// Where a phone points, in window fractions or beside the window, if that changed since
    /// the last [`Menu::pads`].
    fn phone_point(&mut self) -> Option<Option<[f32; 2]>> {
        None
    }
    /// How many controllers are connected, where that is known.
    fn pad_count(&self) -> Option<usize> {
        None
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Screen {
    Home,
    Game(usize),
    Options,
    Messages,
    Folders,
    SaveData,
    /// A title is being built first.
    Waiting,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
enum Transition {
    #[default]
    Idle,
    FadeOut {
        key: String,
        since: Option<f64>,
    },
    Loading,
    Playing,
    Returning(Option<WindowFrame>),
    FadeIn(f64),
}

#[cfg(not(target_arch = "wasm32"))]
const FADE_SECONDS: f64 = motion::HANDOFF;

pub(crate) struct State {
    pub(crate) menu: Box<dyn Menu>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) handoff: NativeWindow,
    #[cfg(not(target_arch = "wasm32"))]
    pulse: crate::pulse::Pulse,
    cache: Option<ImageCache>,
    art: Option<Art>,
    #[cfg(target_os = "macos")]
    pub(crate) hand: crate::pointer::Hand,
    tiles: Vec<Tile>,
    banners: Vec<Option<Image>>,
    pager: Pager,
    /// How far the messages or folders are scrolled, in lines.
    listed: usize,
    screen: Screen,
    /// The open game's own banner and sound.
    open: Option<title::Open>,
    /// The game page asks before Remove.
    /// The game or folder on the open page that a question about removing it is about.
    asking: Option<usize>,
    /// The settings menu, while it is open (the Options screen).
    pub(crate) settings: Option<crate::settings::Settings>,
    pub(crate) panel: Option<Panel>,
    saves: save_data::Page,
    busy: Option<String>,
    messages: Vec<String>,
    unread: usize,
    running: bool,
    /// The menu is back, and the last game still writes its saves.
    saving: bool,
    minute: u32,
    colon: bool,
    autostart: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    autonext: Option<String>,
    /// `ALCHEMII_HOME_PRESS=<seconds>=<key>[,…]`: presses in the title bar's menu.
    #[cfg(not(target_arch = "wasm32"))]
    presses: Vec<(std::time::Instant, String)>,
    /// `ALCHEMII_HOME_AGAIN=<n>`: how often to choose Try again by itself.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) autoagain: u32,
    pub(crate) focus: crate::focus::Focus<State>,
    /// Gamepads navigate only while the window has the system's focus.
    window_focused: Arc<AtomicBool>,
    unfocused: Option<rune::time::Instant>,
    /// The window is minimised, hidden or covered.
    hidden: Arc<AtomicBool>,
    /// The controllers counted last, for the sound of one coming or going.
    pads_seen: Option<usize>,
    /// A game showed over the menu at the last poll.
    playing: bool,
    /// The player's own Wii Menu, as last polled.
    wii_menu: WiiMenu,
    /// The dialog that sets it up is open.
    setting_up: bool,
    /// What [`Screen::Waiting`] shows, as last polled.
    waiting: Option<GettingReady>,
    /// The title bar's menu is open.
    title_open: bool,
    /// Wii games open their own HOME Menu, as that menu last read it.
    guest_home: bool,
}

/// The music stops once another window has had the focus this long.
const UNFOCUSED: Duration = Duration::from_secs(8);
/// A button still held from the game's menu is not for this one, in seconds after it is back.
#[cfg(not(target_arch = "wasm32"))]
const LET_GO: f64 = 0.5;
/// Controllers found this soon after the menu opens were there already, in seconds.
const PADS_SETTLE: f64 = 3.;

/// Where `run` leaves the app's handle, for hiding the window while a game runs.
type HandleSlot = Arc<Mutex<Option<rune::AppHandle<State>>>>;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct NativeWindow {
    transition: Transition,
    black: f32,
    geometry: Option<WindowFrame>,
    app: HandleSlot,
    window: Arc<Mutex<Option<rune::WindowHandle>>>,
    returning_drawn: bool,
    /// The menu is back on the screen, while the game's process may still be writing.
    back: bool,
    /// When it came back, on the menu's clock.
    back_at: f64,
    /// Waits for the menu to be there.
    notice: Option<Notice>,
    /// What was started last, to try it again.
    last: Option<String>,
    reopen: crate::reopen::Reopen,
    /// `ALCHEMII_RUNE_REFUSE_WINDOW=<n>`: the next tries to bring the window back that fail.
    refusals: Cell<u32>,
    /// The last try was one of them, or the window went because pictures were refused.
    refused: Cell<bool>,
    /// How often it went for that since the last game.
    renewed: u32,
    /// It went before the game's was there, to leave the game its memory.
    gave_way: bool,
    /// Lets a test have pictures refused.
    #[cfg(test)]
    pub(crate) unpainted: Cell<bool>,
}

/// Which page of tiles shows, and how far a finger has pulled it.
struct Pager {
    /// The layout the last view used. The view refits the page when the window changes how
    /// many tiles it holds, so both are cells.
    grid: Cell<Grid>,
    page: Cell<usize>,
    /// The page the last turn left, mounted until the slide has passed it.
    from: Cell<usize>,
    /// Points the open page is pulled right of its place.
    drag: f32,
    held: bool,
    /// Past the first or last page: a short lean that springs back.
    lean: Live<[f32; 2]>,
    /// The tiles have made their entrance.
    arrived: bool,
    /// They have all come in: later ones don't wait their turn.
    settled: bool,
}

impl Default for Pager {
    fn default() -> Self {
        Pager {
            grid: Cell::new(Grid::new(1280., 800., 0.)),
            page: Cell::new(0),
            from: Cell::new(0),
            drag: 0.,
            held: false,
            lean: Live::new([0.; 2]),
            arrived: false,
            settled: false,
        }
    }
}

/// A game page's buttons: the large one beside Wii Menu, and the small ones.
#[derive(Default)]
struct Actions {
    start: Option<&'static str>,
    more: Vec<More>,
}

#[derive(Clone, Copy)]
enum More {
    Fresh,
    Earlier,
    Record,
    Rebuild,
    Remove,
}

impl Actions {
    fn fresh(&self) -> bool {
        self.more.iter().any(|more| matches!(more, More::Fresh))
    }
}

impl More {
    fn button(self) -> (&'static str, &'static str) {
        match self {
            More::Fresh => ("menu-start-fresh", "Start fresh"),
            More::Earlier => ("menu-earlier-place", "Earlier place"),
            More::Record => ("menu-record", "Record"),
            More::Rebuild => ("menu-rebuild", "Rebuild"),
            More::Remove => ("menu-remove", "Remove"),
        }
    }

    fn does(self, s: &mut State) {
        let Screen::Game(i) = s.screen else { return };
        match self {
            More::Fresh => s.start_with(i, FRESH),
            More::Earlier => s.start_with(i, EARLIER),
            More::Record => s.start_with(i, RECORD),
            More::Rebuild => s.leave_with(|menu, key| menu.rebuild(key)),
            More::Remove => {
                s.asking = Some(i);
                s.focus.put(None);
                cue::play(Cue::Dialog);
            }
        }
    }
}

/// Messages or folders on the screen at once.
const LISTED: usize = 5;

impl State {
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn design_build(&mut self, progress: Option<f32>) {
        let tile = &mut self.tiles[0];
        tile.needs_build = progress.is_some();
        tile.progress = progress;
        tile.status = format!("Compiling {:.0}%", progress.unwrap_or_default() * 100.);
    }

    /// Points per unit on the open screen.
    fn unit(&self, w: f32, h: f32) -> f32 {
        match (self.screen, &self.settings) {
            (Screen::Home, _) => grid::unit(w, h),
            (Screen::Options, Some(settings)) => {
                Frame::new(w, h, settings.shown_players().as_deref()).u
            }
            _ => self.sheet(w, h).u,
        }
    }

    /// What the open game's page offers. Start fresh stands under Start, one step down from it.
    fn actions(&self, tall: bool) -> Actions {
        let Screen::Game(i) = self.screen else {
            return Actions::default();
        };
        let Some(t) = self.tiles.get(i) else {
            return Actions::default();
        };
        let start = match &t.unavailable {
            Some(_) if t.needs_build => Some("Retry"),
            None if !t.needs_build => Some("Start"),
            // The preview carries the live spinner, or the line under it says why not.
            _ => None,
        };
        let ready = start == Some("Start");
        let more = [
            (true, More::Remove),
            (ready && self.menu.rebuilds(), More::Rebuild),
            (ready && t.kept_place, More::Earlier),
            (ready && self.menu.records(), More::Record),
        ];
        let mut more: Vec<More> = more
            .into_iter()
            .filter_map(|(offered, action)| offered.then_some(action))
            .collect();
        if ready && self.menu.fresh_starts() {
            let count = more.len() + 1;
            let under = if tall && count > 2 {
                // Two side by side: Remove goes last.
                more.rotate_left(1);
                1
            } else {
                count.div_ceil(2)
            };
            more.insert(under, More::Fresh);
        }
        Actions { start, more }
    }

    fn sheet(&self, w: f32, h: f32) -> ui::Sheet {
        let (count, narrowest) = match self.screen {
            Screen::Game(_) => {
                let actions = self.actions(ui::tall(w, h));
                let main = 1 + usize::from(actions.start.is_some());
                return ui::Sheet::main(w, h, main, actions.more.len(), actions.fresh());
            }
            Screen::Folders => (1 + usize::from(self.menu.has_folders()), 172.),
            Screen::Messages => (1 + usize::from(self.menu.offers(Kind::Log)), 172.),
            Screen::SaveData => (self.save_buttons(), 210.),
            _ => (1, 172.),
        };
        ui::Sheet::new(w, h, count, narrowest)
    }

    pub(crate) fn pages(&self) -> usize {
        // The disc occupies slot zero. Keep a second page of empty channels
        // visible past the edge of even a small library.
        (self.tiles.len() + 1)
            .div_ceil(self.pager.grid.get().per_page())
            .max(2)
    }

    /// The room at the top of the tiles for the title bar's menu.
    pub(crate) fn head(&self) -> f32 {
        if self.choices().any() {
            main_screen::BAR
        } else {
            0.
        }
    }

    pub(crate) fn page(&self) -> usize {
        self.pager.page.get()
    }

    /// Lays the menu out for the window, keeping the page's first tile in view.
    fn fit(&self, w: f32, h: f32) -> Grid {
        let grid = Grid::new(w, h, self.head());
        let before = self.pager.grid.replace(grid).per_page();
        if before != grid.per_page() {
            let page = self.page() * before / grid.per_page();
            self.pager.page.set(page.min(self.pages() - 1));
            self.pager.from.set(self.page());
        }
        grid
    }

    /// Slides to `page`, wherever the last turn or a finger left the track.
    pub(crate) fn go_to_page(&mut self, page: usize) {
        let (grid, now) = (self.pager.grid.get(), self.page());
        let page = page.min(self.pages() - 1);
        self.pager.drag = 0.;
        self.pager.held = false;
        if page == now {
            return;
        }
        let forward = page > now;
        self.pager.from.set(now);
        self.pager.page.set(page);
        // The focus enters at the same row, on the side the page came from. A row without
        // games gives it to the last one that has some.
        let last = self.tiles.len();
        self.focus.turn(|slot| {
            let row = slot % grid.per_page() / grid.cols;
            let column = if forward { 0 } else { grid.cols - 1 };
            let first = page * grid.per_page();
            (0..=row)
                .rev()
                .map(|row| first + row * grid.cols + column)
                .find(|&slot| slot <= last)
                .unwrap_or(first)
        });
        cue::play(Cue::Page { forward });
    }

    /// One page on or back; at the first and last page it leans and springs back.
    pub(crate) fn turn(&mut self, forward: bool) {
        let page = self.page();
        if if forward {
            page + 1 < self.pages()
        } else {
            page > 0
        } {
            self.go_to_page(if forward { page + 1 } else { page - 1 });
            return;
        }
        self.pager.drag = 0.;
        self.pager.held = false;
        if !motion::reduced() {
            let lean = self.pager.grid.get().slice * if forward { -0.6 } else { 0.6 };
            self.pager.lean.pulse([lean, 0.], [0.; 2], motion::LEAN);
        }
        cue::play(Cue::Edge { forward });
    }

    /// The page follows a finger `travel` points from where it took hold, stiffer past the ends.
    fn pull(&mut self, travel: f32) {
        let past =
            (travel > 0. && self.page() == 0) || (travel < 0. && self.page() + 1 == self.pages());
        let stride = self.pager.grid.get().stride;
        self.pager.held = true;
        self.pager.drag = if past {
            travel * 0.22
        } else {
            travel.clamp(-stride, stride)
        };
    }

    /// The finger let go: a clear pull or a flick turns the page, anything less settles back.
    fn release(&mut self, travel: f32, speed: f32) {
        let far = travel.abs() > self.pager.grid.get().stride * 0.18;
        let flick = travel.abs() > 12. && speed.abs() > 350. && speed.signum() == travel.signum();
        if far || flick {
            let forward = travel < 0.;
            let edge = if forward {
                self.page() + 1 == self.pages()
            } else {
                self.page() == 0
            };
            if edge {
                cue::play(Cue::Edge { forward });
            } else {
                self.turn(forward);
            }
        }
        self.pager.drag = 0.;
        self.pager.held = false;
    }

    /// Opens another screen of the menu.
    fn show(&mut self, screen: Screen) {
        if self.screen == screen {
            return;
        }
        self.listed = 0;
        self.asking = None;
        self.pager.drag = 0.;
        self.pager.held = false;
        self.screen = screen;
        cue::play(match screen {
            Screen::Home => Cue::Back,
            Screen::Game(_) => Cue::Preview,
            _ => Cue::Screen,
        });
    }

    /// Scrolls the messages or folders: `lines` earlier in the list, or later when negative.
    fn scroll(&mut self, lines: i32) {
        let length = match self.screen {
            Screen::Messages => self.messages.len(),
            Screen::Folders => self.menu.folders().len(),
            Screen::SaveData => return self.scroll_saves(lines),
            _ => return,
        };
        self.listed = self
            .listed
            .saturating_add_signed(-lines as isize)
            .min(length.saturating_sub(LISTED));
    }

    /// Does something to the open game, then goes back to the channels.
    fn leave_with(&mut self, does: impl FnOnce(&mut dyn Menu, &str) -> Result<(), String>) {
        if let Screen::Game(i) = self.screen
            && let Some(key) = self.tiles.get(i).map(|t| t.key.clone())
        {
            if let Err(error) = does(&mut *self.menu, &key) {
                self.fail(error);
            }
            self.screen = Screen::Home;
        }
    }

    /// A folder the player chose for its games.
    pub(crate) fn add_folder(&mut self, folder: std::path::PathBuf) {
        match self.menu.add_folder(folder) {
            // The new one is last: show it.
            Ok(()) => self.listed = self.menu.folders().len().saturating_sub(LISTED),
            Err(error) => self.fail(error),
        }
    }

    /// Asks before the menu stops looking in a folder.
    fn ask_folder(&mut self, folder: usize) {
        self.asking = Some(folder);
        self.focus.put(None);
        cue::play(Cue::Dialog);
    }

    fn remove_folder(&mut self, folder: usize) {
        self.asking = None;
        if let Err(error) = self.menu.remove_folder(folder) {
            self.fail(error);
        }
        self.scroll(0);
    }

    pub(crate) fn open_game(&mut self, game: usize) {
        self.show(Screen::Game(game));
    }

    fn reload(&mut self) -> bool {
        let tiles = self.menu.tiles();
        if tiles == self.tiles {
            return false;
        }
        // A tile that was building is ready to play.
        if tiles.iter().any(|tile| {
            !tile.needs_build
                && self.tiles.iter().any(|old| {
                    old.name == tile.name && old.needs_build && old.unavailable.is_none()
                })
        }) {
            cue::play(Cue::Built);
        }
        // Stage and percentage changes must not re-decode every banner.
        let cache = self.cache.as_ref();
        self.banners = tiles
            .iter()
            .enumerate()
            .map(|(i, tile)| {
                if self
                    .tiles
                    .get(i)
                    .is_some_and(|old| old.banner == tile.banner && old.picture == tile.picture)
                {
                    return self.banners[i].clone();
                }
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(picture) = &tile.picture {
                    let [w, h] = crate::cover::SIZE;
                    return Some(cache?.rgba(w as u32, h as u32, picture.still.clone()));
                }
                let rgba = tile
                    .banner
                    .as_ref()
                    .filter(|rgba| rgba.len() == 96 * 32 * 4)?;
                Some(channels::banner(cache?, rgba))
            })
            .collect();
        self.tiles = tiles;
        self.pager.page.set(self.page().min(self.pages() - 1));
        if let Screen::Game(i) = self.screen
            && i >= self.tiles.len()
        {
            self.screen = Screen::Home;
        }
        true
    }

    fn start(&mut self, i: usize) {
        self.start_with(i, "");
    }

    /// `how` is empty, [`FRESH`], [`EARLIER`] or [`RECORD`].
    fn start_with(&mut self, i: usize, how: &str) {
        let Some(tile) = self.tiles.get(i) else {
            return;
        };
        let key = format!("{how}{}", tile.key);
        if how == RECORD
            && let Err(error) = self.menu.check_record(&tile.key)
        {
            self.fail(error);
            return;
        }
        self.start_key(key);
    }

    /// Starts what [`Menu::play`] knows by `key`.
    fn start_key(&mut self, key: String) {
        self.screen = Screen::Home;
        self.title_open = false;
        #[cfg(not(target_arch = "wasm32"))]
        if self.menu.native_handoff() {
            self.handoff.transition = Transition::FadeOut { key, since: None };
            cue::play(Cue::Start);
            return;
        }
        match self.menu.play(&key) {
            Ok(()) => cue::play(Cue::Start),
            Err(error) => self.fail(error),
        }
    }

    fn add(&mut self, files: Vec<std::path::PathBuf>) {
        if files.is_empty() {
            return;
        }
        match self.menu.add(files) {
            Ok(()) => self.busy = Some("Reading the new game…".to_owned()),
            Err(error) => self.fail(error),
        }
    }

    pub(crate) fn open_panel(&mut self, kind: Kind) {
        cue::play(Cue::Dialog);
        self.panel = Some(Panel::new(kind, self.menu.panel(kind)));
    }

    fn restore_settings(&mut self) {
        if let Some(settings) = &mut self.settings {
            let page = settings.page;
            *settings = crate::settings::Settings::open(self.menu.as_mut());
            settings.page = page;
        }
    }

    fn panel_action(&mut self, action: Action, _: &mut Tx) {
        let Some(panel) = &mut self.panel else { return };
        let Some(action) = panel.resolve(action) else {
            return;
        };
        let kind = panel.kind;
        match action {
            Action::Back => {
                self.panel = None;
                cue::play(Cue::Back);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Action::Again => {
                self.panel = None;
                if let Some(key) = self.handoff.last.clone() {
                    self.start_key(key);
                }
            }
            _ => {
                let result = self.menu.panel_action(kind, action);
                let saved = result.is_ok() && matches!(kind, Kind::Dsu(..));
                panel.message = result.unwrap_or_else(|error| error);
                panel.update(self.menu.panel(kind));
                if saved {
                    self.restore_settings();
                }
            }
        }
    }

    pub(crate) fn open_settings(&mut self) {
        self.settings = Some(crate::settings::Settings::open(self.menu.as_mut()));
        self.show(Screen::Options);
    }

    pub(crate) fn close_settings(&mut self) {
        self.settings = None;
        self.menu.dsu_stop();
        self.show(Screen::Home);
    }

    /// Something the player asked for didn't work.
    fn fail(&mut self, error: String) {
        cue::play(Cue::Error);
        self.note(error);
    }

    /// Picks the music for what shows. Between games and while nobody is looking: none.
    fn music(&mut self, playing: bool) {
        if self
            .settings
            .as_ref()
            .is_none_or(|settings| settings.page != crate::settings::Page::Sounds)
        {
            sound::end_audition();
        }
        if self.window_focused.load(Ordering::Relaxed) {
            self.unfocused = None;
        } else {
            self.unfocused.get_or_insert_with(rune::time::Instant::now);
        }
        let away = self.hidden.load(Ordering::Relaxed)
            || self.unfocused.is_some_and(|at| at.elapsed() >= UNFOCUSED);
        #[cfg(not(target_arch = "wasm32"))]
        let leaving = !matches!(
            self.handoff.transition,
            Transition::Idle | Transition::FadeIn(_)
        );
        #[cfg(target_arch = "wasm32")]
        let leaving = false;
        sound::title(self.open.as_ref().and_then(title::Open::sound));
        if playing || self.running || leaving {
            sound::scene(None, 0.35);
        } else if away {
            sound::scene(None, 1.5);
        } else if self.settings.is_some() {
            sound::scene(Some(Piece::Settings), 1.2);
        } else {
            sound::scene(Some(Piece::Menu), 1.8);
        }
    }

    /// A game could not start or go on: says so in the middle of the screen.
    #[cfg(not(target_arch = "wasm32"))]
    fn tell(&mut self, notice: Notice) {
        alchemii_runtime::desktop::trace_handoff(format_args!("{notice:?}"));
        cue::play(Cue::Error);
        let again = notice.again && self.handoff.last.is_some();
        let mut panel = Panel::new(
            Kind::Notice,
            Ok(Content::Notice {
                text: notice.text,
                details: notice.details,
                open: false,
                again,
            }),
        );
        panel.select_last();
        if again {
            panel.selected -= 1;
        }
        self.panel = Some(panel);
    }

    pub(crate) fn note(&mut self, text: String) {
        self.messages.push(text);
        if self.messages.len() > 50 {
            self.messages.remove(0);
        }
        self.unread += 1;
    }

    fn pic(&self, picture: Picture) -> El {
        match &self.art {
            Some(art) => el().pixels(art.image(picture).pixels()),
            None => el(),
        }
    }
}

impl crate::focus::Focused for State {
    fn focus(&self) -> &crate::focus::Focus<Self> {
        &self.focus
    }
}

impl crate::settings::Host for State {
    fn settings(&self) -> Option<&crate::settings::Settings> {
        self.settings.as_ref()
    }

    fn settings_mut(&mut self) -> Option<&mut crate::settings::Settings> {
        self.settings.as_mut()
    }

    fn save_settings(&mut self) {
        if let Some(settings) = &mut self.settings {
            settings.save(self.menu.as_mut());
        }
    }

    fn offers(&self, kind: Kind) -> bool {
        kind != Kind::Storage && self.menu.offers(kind)
    }

    fn games_folders(&self) -> bool {
        self.menu.has_folders()
    }

    fn open_games_folders(&mut self) {
        self.settings = None;
        self.show(Screen::Folders);
    }

    fn open_panel(&mut self, kind: Kind) {
        State::open_panel(self, kind);
    }

    fn note(&mut self, text: String) {
        State::note(self, text);
    }

    fn close_settings(&mut self) {
        State::close_settings(self);
    }

    fn leave(&mut self) {
        cue::play(Cue::Back);
        State::close_settings(self);
    }

    fn pic(&self, picture: Picture) -> El {
        State::pic(self, picture)
    }

    fn subtitle(&self) -> &str {
        "Wii Menu"
    }
}

/// Runs the home menu until its window closes.
pub fn run(menu: Box<dyn Menu>) -> Result<(), String> {
    let (app, handle) = app(menu);
    #[cfg(not(target_arch = "wasm32"))]
    rune::orderly_exit();
    sound::start(sound::Place::Menu);
    *handle
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(app.handle());
    #[cfg(not(target_arch = "wasm32"))]
    return crate::unseen::run(app, (1280., 800.));
    #[cfg(target_arch = "wasm32")]
    app.try_run()
}

/// The number a test hook's environment variable holds.
#[cfg(not(target_arch = "wasm32"))]
fn count(name: &str) -> u32 {
    std::env::var(name)
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// The home menu's app, as [`run`] opens it and as the headless tests drive it.
pub(crate) fn app(menu: Box<dyn Menu>) -> (rune::App<State>, HandleSlot) {
    let handle = Arc::new(Mutex::new(None));
    #[cfg(not(target_arch = "wasm32"))]
    let (menu, first) = {
        let mut menu = menu;
        let first = menu.start_first();
        (menu, first)
    };
    let state = State {
        menu,
        #[cfg(not(target_arch = "wasm32"))]
        handoff: NativeWindow {
            app: handle.clone(),
            black: if first.is_some() { 1. } else { 0. },
            transition: first.map_or(Transition::Idle, |key| Transition::FadeOut {
                key,
                since: None,
            }),
            refusals: Cell::new(count("ALCHEMII_RUNE_REFUSE_WINDOW")),
            ..Default::default()
        },
        #[cfg(not(target_arch = "wasm32"))]
        pulse: Default::default(),
        cache: None,
        art: None,
        #[cfg(target_os = "macos")]
        hand: Default::default(),
        tiles: Vec::new(),
        banners: Vec::new(),
        pager: Pager::default(),
        listed: 0,
        screen: Screen::Home,
        open: None,
        asking: None,
        settings: None,
        panel: None,
        saves: save_data::Page::default(),
        busy: None,
        messages: Vec::new(),
        unread: 0,
        running: false,
        saving: false,
        minute: 60,
        colon: true,
        autostart: std::env::var("ALCHEMII_HOME_START")
            .ok()
            .filter(|name| !name.is_empty()),
        #[cfg(not(target_arch = "wasm32"))]
        autonext: std::env::var("ALCHEMII_HOME_NEXT")
            .ok()
            .filter(|name| !name.is_empty()),
        #[cfg(not(target_arch = "wasm32"))]
        presses: main_screen::presses("ALCHEMII_HOME_PRESS"),
        #[cfg(not(target_arch = "wasm32"))]
        autoagain: count("ALCHEMII_HOME_AGAIN"),
        focus: crate::focus::Focus::default(),
        window_focused: Arc::new(AtomicBool::new(true)),
        unfocused: None,
        hidden: Arc::new(AtomicBool::new(false)),
        pads_seen: None,
        playing: false,
        wii_menu: WiiMenu::Unknown,
        setting_up: false,
        waiting: None,
        title_open: false,
        guest_home: false,
    };
    let window_focused = state.window_focused.clone();
    let hidden = state.hidden.clone();
    #[cfg(not(target_arch = "wasm32"))]
    let native_window = state.handoff.window.clone();
    let mut spec = AppSpec::without_init("Alchemii", (1280.0, 800.0), view);
    spec.min_size = Some((640.0, 400.0));
    spec.setup = Some(setup);
    spec.poll = Some(poll);
    spec.on_key = Some(on_key);
    let app = spec
        .with_state(state)
        .chrome(rune::Chrome {
            // A press on a control in the title bar must not move the window.
            drag_regions: true,
            ..rune::Chrome::DEFAULT
        })
        .args(Vec::new())
        .compositor(moving::Mover::new(hidden))
        .on_window_focus(move |event| {
            window_focused.store(event.focused(), Ordering::Relaxed);
            #[cfg(not(target_arch = "wasm32"))]
            if std::env::var_os("ALCHEMII_RUNE_HANDOFF_TRACE").is_some() {
                eprintln!("rune menu focus: {}", event.focused());
            }
        });
    #[cfg(not(target_arch = "wasm32"))]
    let app = {
        let menu_handle = app.handle();
        app.on_window(move |window| {
            *native_window
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(window.clone());
        })
        .on_window_geometry(|s, geometry, _| {
            s.handoff.geometry = Some(WindowFrame::from_geometry(geometry));
            false
        })
        .on_frame_drawn(move |rt| {
            if matches!(rt.state.handoff.transition, Transition::Returning(None))
                && !rt.state.handoff.returning_drawn
            {
                menu_handle.update(|s, tx| {
                    if matches!(s.handoff.transition, Transition::Returning(None))
                        && !s.handoff.returning_drawn
                    {
                        s.handoff.returning_drawn = true;
                        tx.after_presented(|s: &mut State, outcome, _| {
                            if matches!(s.handoff.transition, Transition::Returning(None)) {
                                if matches!(outcome, rune::PresentedOutcome::Presented(_)) {
                                    handoff::log("menu presented", s.handoff.frame());
                                    s.menu.menu_presented();
                                    s.handoff.back = true;
                                } else {
                                    s.handoff.returning_drawn = false;
                                }
                            }
                        });
                    }
                });
            }
        })
    };
    let app = app.on_visibility(|s: &mut State, shown: bool, _tx: &mut Tx| {
        s.hidden.store(!shown, Ordering::Relaxed);
        s.music(s.playing);
        #[cfg(target_os = "macos")]
        s.hand.visible(shown, _tx);
    });
    // Hidden behind a game, the menu gives its device and pictures back: what the game may have
    // there depends on what the system has free. One frame of latency also makes its swapchain on
    // Wayland the smallest one.
    #[cfg(target_os = "linux")]
    let app = {
        crate::refused::watch();
        app.release_gpu_when_closed().frame_latency(1)
    };
    #[cfg(target_os = "macos")]
    let app = app
        .on_window_event(|s, e, tx| {
            if matches!(e, rune::WindowEvent::PointerMoved { .. }) {
                s.focus.rest_point();
            }
            s.hand.event(e, tx)
        })
        .on_close(|s, tx| s.hand.leave(tx));
    (app, handle)
}

fn setup(s: &mut State, waker: Waker) {
    let cache = ImageCache::new(waker);
    let art = Art::load(&cache);
    #[cfg(not(target_arch = "wasm32"))]
    art.finish();
    s.art = Some(art);
    s.cache = Some(cache);
    s.reload();
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(handle) = &*s
        .handoff
        .app
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    {
        s.pulse.watch(handle.clone(), late_poll);
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl NativeWindow {
    fn frame(&self) -> Option<WindowFrame> {
        let window = self
            .window
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        WindowFrame::sample(window.as_ref(), self.geometry)
    }

    fn show(&self, visible: bool) {
        if visible {
            let left = self.refusals.get();
            self.refusals.set(left.saturating_sub(1));
            self.refused.set(left > 0);
            if left > 0 {
                return;
            }
        }
        if let Some(handle) = &*self
            .app
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            if visible {
                crate::unseen::front(handle);
            } else {
                handle.hide();
            }
        }
    }

    fn busy(&self) -> bool {
        !matches!(self.transition, Transition::Idle)
    }

    /// Whether the system refused pictures of the menu, which would stay missing.
    fn pictures_refused(&self) -> bool {
        #[cfg(test)]
        return self.unpainted.take();
        #[cfg(all(not(test), target_os = "linux"))]
        return crate::refused::take();
        #[cfg(all(not(test), not(target_os = "linux")))]
        false
    }

    /// Why the menu has no window now, though it is the menu's turn.
    pub(crate) fn missing(&self) -> Option<String> {
        if matches!(self.transition, Transition::Loading | Transition::Playing) {
            return None;
        }
        if self.refused.get() {
            return Some("not enough memory for the window".into());
        }
        self.app
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()?
            .window_error()
    }

    #[cfg(test)]
    pub(crate) fn refuse(&self, tries: u32) {
        self.refusals.set(tries);
    }

    #[cfg(test)]
    pub(crate) fn gave_way(&self) -> bool {
        self.gave_way
    }

    #[cfg(test)]
    pub(crate) fn refusals_left(&self) -> u32 {
        self.refusals.get()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn update_transition(
    s: &mut State,
    window: GameWindow,
    running: bool,
    dt: f64,
    tx: &mut Tx,
) -> bool {
    let native = &mut s.handoff;
    let window = match window {
        GameWindow::Starving if matches!(native.transition, Transition::Loading) => {
            if !std::mem::replace(&mut native.gave_way, true) {
                eprintln!("window: the menu's goes early, for the game's memory");
                native.show(false);
            }
            return false;
        }
        GameWindow::Starving => GameWindow::Booting,
        window => window,
    };
    if matches!(window, GameWindow::Idle | GameWindow::Booting) {
        native.back = false;
    }
    match (&mut native.transition, window) {
        (Transition::FadeOut { key, since }, _) => {
            let elapsed = dt - *since.get_or_insert(dt);
            // An app that starts with a game is covered from its first frame.
            native.black = native
                .black
                .max((elapsed / FADE_SECONDS).clamp(0., 1.) as f32);
            // The last game's process has to end first; it is still writing its saves.
            if elapsed >= FADE_SECONDS && !running {
                let key = std::mem::take(key);
                native.last = Some(key.clone());
                let frame = native.frame();
                handoff::log("menu launch frame", frame);
                s.menu.window_frame(frame);
                if let Err(error) = s.menu.play(&key) {
                    native.transition = Transition::FadeIn(dt);
                    native.notice = Some(s.menu.notice().unwrap_or(Notice {
                        text: error,
                        ..Default::default()
                    }));
                } else {
                    native.transition = Transition::Loading;
                }
            }
        }
        (
            Transition::Loading | Transition::Idle | Transition::Returning(_),
            GameWindow::Booting,
        ) => {
            if matches!(native.transition, Transition::Loading) {
                return false;
            }
            native.black = 1.;
            native.transition = Transition::Loading;
        }
        (Transition::Loading | Transition::Idle, GameWindow::Presented) => {
            handoff::log("menu hidden", None);
            #[cfg(target_os = "macos")]
            s.hand.leave(tx);
            native.show(false);
            native.gave_way = false;
            native.transition = Transition::Playing;
            sound::rest();
        }
        (
            Transition::Loading | Transition::Playing | Transition::Idle,
            GameWindow::Returning(frame) | GameWindow::Switching(frame),
        ) if !native.back => {
            native.black = 1.;
            native.returning_drawn = false;
            native.renewed = 0;
            // HOME's settings may have changed the look or the sounds.
            crate::theme::reload();
            let pending = frame.filter(|frame| !frame.restore(tx, native.frame()));
            native.transition = Transition::Returning(pending);
            native.gave_way = false;
            native.show(true);
        }
        (
            Transition::Returning(Some(frame)),
            GameWindow::Returning(_) | GameWindow::Switching(_),
        ) => {
            let frame = *frame;
            if !frame.restore(tx, native.frame()) {
                return false;
            }
            native.transition = Transition::Returning(None);
        }
        (
            Transition::Playing | Transition::Returning(_) | Transition::Loading,
            GameWindow::Idle,
        ) => {
            let gave_way = std::mem::take(&mut native.gave_way);
            if gave_way || matches!(native.transition, Transition::Playing) {
                native.show(true);
            }
            if !matches!(native.transition, Transition::Loading) {
                cue::play(Cue::Return);
            }
            native.transition = Transition::FadeIn(dt);
        }
        (Transition::Returning(None), GameWindow::Returning(_)) if native.back => {
            cue::play(Cue::Return);
            native.back_at = dt;
            native.transition = Transition::FadeIn(dt);
        }
        (Transition::FadeIn(since), GameWindow::Idle | GameWindow::Returning(_)) => {
            native.black = (1. - (dt - *since) / FADE_SECONDS).clamp(0., 1.) as f32;
            if native.black == 0. {
                handoff::log("menu usable", None);
                native.transition = Transition::Idle;
            }
        }
        _ => return false,
    }
    true
}

/// How often the menu makes its window anew after one game because pictures are missing.
#[cfg(not(target_arch = "wasm32"))]
const RENEWALS: u32 = 3;

/// Opens the window again if the system refused it when the game ended.
#[cfg(not(target_arch = "wasm32"))]
fn bring_back(s: &mut State, game: bool, dt: f64, tx: &mut Tx) {
    use crate::reopen::Step;
    if !game
        && s.handoff.renewed < RENEWALS
        && matches!(
            s.handoff.transition,
            Transition::Idle | Transition::FadeIn(_)
        )
        && s.handoff.missing().is_none()
        && s.handoff.pictures_refused()
    {
        s.handoff.renewed += 1;
        eprintln!("window: no memory for a picture of the menu, making the window anew");
        s.handoff.show(false);
        s.handoff.refused.set(true);
        // Rune would not hide it at all if it were opened in the same step.
        return;
    }
    let missing = s.handoff.missing();
    // The game keeps its window until the menu's is there, and its memory with it.
    if game
        && missing.is_some()
        && matches!(s.handoff.transition, Transition::Returning(_))
        && !std::mem::replace(&mut s.handoff.returning_drawn, true)
    {
        s.menu.menu_presented();
    }
    match s.handoff.reopen.step(missing.is_some(), game, dt) {
        Step::Rest => {}
        Step::Open => {
            handoff::log("menu window again", None);
            s.handoff.show(true);
        }
        Step::Restart => {
            if s.menu.restart(&missing.unwrap_or_default()) {
                tx.close_window();
            }
        }
    }
}

/// Polls without a frame if the window has not done it for too long (see [`crate::pulse`]).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn late_poll(s: &mut State, now: std::time::Instant, tx: &mut Tx) -> bool {
    s.pulse.overdue(now).is_some_and(|clock| poll(s, clock, tx))
}

fn poll(s: &mut State, dt: f64, tx: &mut Tx) -> bool {
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    let mut news = s.menu.poll();
    #[cfg(not(target_arch = "wasm32"))]
    s.pulse.polled(dt);
    #[cfg(not(target_arch = "wasm32"))]
    if alchemii_runtime::desktop::ending::requested() && s.menu.close() || s.menu.over() {
        tx.close_window();
    }
    let mut changed = news.busy != s.busy || !news.messages.is_empty();
    if s.pager.arrived {
        s.pager.settled |= dt > 1.;
    } else {
        s.pager.arrived = true;
        changed = true;
        if !motion::reduced() {
            tx.animated();
        }
    }
    s.busy = news.busy;
    #[cfg(not(target_arch = "wasm32"))]
    {
        changed |= update_transition(s, news.game_window, news.running, dt, tx);
        bring_back(s, news.running, dt, tx);
        // The player is back at the menu, whatever the last game still has to write.
        let saving = news.running && s.handoff.back;
        news.running &= !saving;
        if std::mem::replace(&mut s.saving, saving) && !saving && s.screen == Screen::SaveData {
            s.saves_written();
            changed = true;
        }
        s.handoff.notice = s.menu.notice().or(s.handoff.notice.take());
        if !s.handoff.busy()
            && s.panel.is_none()
            && let Some(notice) = s.handoff.notice.take()
        {
            let again = notice.again && s.autoagain > 0;
            s.tell(notice);
            changed = true;
            if again {
                s.autoagain -= 1;
                // It is the selected button.
                if let Some(action) = s.panel.as_mut().and_then(|p| p.navigate(Navigate::Select)) {
                    s.panel_action(action, tx);
                }
            }
        }
    }
    s.running = news.running;
    if s.playing && !news.playing {
        cue::play(Cue::Return);
    }
    s.playing = news.playing;
    #[cfg(not(target_arch = "wasm32"))]
    // Without a window nothing reports a picture.
    if (cfg!(test) || crate::unseen::wanted())
        && matches!(s.handoff.transition, Transition::Returning(None))
        && !s.handoff.returning_drawn
    {
        s.handoff.returning_drawn = true;
        handoff::log("menu presented", None);
        s.menu.menu_presented();
        s.handoff.back = true;
    }
    changed |= title::follow(s);
    changed |= setup::follow(s);
    changed |= waiting::follow(s);
    s.music(news.playing);
    // The child owns pads until it has exited, even once the menu has become visible again.
    if s.running
        && s.panel
            .as_ref()
            .is_some_and(|panel| panel.kind == Kind::Log)
    {
        s.panel = None;
        changed = true;
    }
    let pads = if s.running { None } else { s.menu.pads() };
    #[cfg(not(target_arch = "wasm32"))]
    let pads = if s.handoff.back_at > 0. && dt < s.handoff.back_at + LET_GO {
        pads.map(|_| Vec::new())
    } else {
        pads
    };
    #[cfg(not(target_arch = "wasm32"))]
    let point = if s.running {
        s.focus.forget_point();
        None
    } else {
        s.menu.phone_point()
    };
    // A count from before a game, or from while the controllers were still being found,
    // says nothing about one coming or going.
    let count = if s.running || news.playing || dt < PADS_SETTLE {
        None
    } else {
        s.menu.pad_count()
    };
    if let (Some(before), Some(now)) = (s.pads_seen, count)
        && before != now
    {
        cue::play(Cue::Pad { on: now > before });
    }
    s.pads_seen = count;
    #[cfg(not(target_arch = "wasm32"))]
    let transitioning = s.handoff.busy();
    #[cfg(target_arch = "wasm32")]
    let transitioning = false;
    #[cfg(not(target_arch = "wasm32"))]
    let fading = matches!(
        s.handoff.transition,
        Transition::FadeOut { .. } | Transition::FadeIn(_)
    );
    #[cfg(target_arch = "wasm32")]
    let fading = false;
    tx.wake_after(Duration::from_millis(if fading {
        8
    } else if transitioning || pads.is_some() {
        16
    } else {
        100
    }));
    if (!transitioning || s.panel.is_some()) && s.window_focused.load(Ordering::Relaxed) {
        for step in pads.into_iter().flatten() {
            if navigate(s, step, tx) {
                if !motion::reduced() {
                    tx.animated();
                }
                changed = true;
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(at) = point
            && s.panel.is_none()
        {
            changed |= s.focus.point(at, std::time::Instant::now());
        }
    }
    #[cfg(target_os = "macos")]
    if !s.running {
        s.hand.phone(s.focus.pointed(), tx);
    }
    // A title's page saved its look and sounds for this page to read again.
    #[cfg(target_arch = "wasm32")]
    if news.changed {
        crate::theme::reload();
        changed = true;
    }
    if news.changed && s.reload() {
        if !motion::reduced() {
            tx.animated();
        }
        changed = true;
    }
    for message in news.messages {
        s.note(message);
    }
    // These hooks drive consecutive tiles through the same path as Start.
    #[cfg(not(target_arch = "wasm32"))]
    if s.handoff.back_at > 0. && s.autostart.is_none() {
        s.autostart = s.autonext.take();
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !s.running
        && !transitioning
        && let Some((_, key)) = s.presses.pop_if(|(at, _)| std::time::Instant::now() >= *at)
    {
        changed |= main_screen::press(s, &key, tx);
    }
    if !s.running
        && !transitioning
        && s.panel.is_none()
        && let Some(start) = &s.autostart
        && let (how, name) = [FRESH, EARLIER, RECORD]
            .into_iter()
            .find_map(|how| Some((how, start.strip_prefix(how)?)))
            .unwrap_or(("", start))
        && let Some(i) = s.tiles.iter().position(|tile| tile.name.contains(name))
    {
        s.autostart = None;
        s.start_with(i, how);
        changed = true;
    }
    if let Some(settings) = &mut s.settings {
        changed |= settings.refresh(s.menu.as_mut());
    }
    if let Some(panel) = &mut s.panel
        && matches!(panel.kind, Kind::Log | Kind::Dsu(..) | Kind::Pads)
    {
        changed |= panel.update(s.menu.panel(panel.kind));
    }
    // Timers for controllers and child-process status aren't frame requests.
    // The only ticking element on an idle home screen is the clock, which stands still while a
    // game covers it.
    if s.screen == Screen::Home && s.panel.is_none() && !transitioning && !s.playing {
        let minute = crate::clock::now().minute;
        let colon = motion::reduced() || (dt as u64).is_multiple_of(2);
        if (minute, colon) != (s.minute, s.colon) {
            s.minute = minute;
            s.colon = colon;
            changed = true;
        }
    }
    changed
}

fn on_key(s: &mut State, e: &KeyEvent, tx: &mut Tx) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    if s.handoff.busy() && s.panel.is_none() {
        if matches!(s.handoff.transition, Transition::Loading)
            && s.menu.offers(Kind::Log)
            && e.key == Key::Enter
        {
            s.open_panel(Kind::Log);
        }
        return true;
    }
    // A Keys row waiting for its key takes the next one, a field being typed into the keys.
    if let Some(settings) = &mut s.settings
        && settings.keyed(&e.key)
    {
        return true;
    }
    let step = match e.key {
        Key::Left => Navigate::Left,
        Key::Right => Navigate::Right,
        Key::Up => Navigate::Up,
        Key::Down => Navigate::Down,
        Key::Enter => Navigate::Select,
        Key::Escape => Navigate::Back,
        Key::PageUp => Navigate::PageLeft,
        Key::PageDown => Navigate::PageRight,
        _ => return false,
    };
    navigate(s, step, tx)
}

/// One step of key or gamepad navigation; false when it did nothing.
fn navigate(s: &mut State, step: Navigate, tx: &mut Tx) -> bool {
    if let Some(panel) = &mut s.panel {
        if let Some(action) = panel.navigate(step) {
            cue::pressed(|| s.panel_action(action, tx));
        }
        return true;
    }
    if s.setting_up {
        setup::navigate(s, step, tx);
        return true;
    }
    if s.title_open {
        main_screen::navigate(s, step, tx);
        return true;
    }
    if matches!(step, Navigate::PageLeft | Navigate::PageRight) {
        let forward = step == Navigate::PageRight;
        if let Some(settings) = &mut s.settings {
            if settings.page == crate::settings::Page::Sounds {
                tx.scroll_page(crate::sounds::LIST, if forward { 1 } else { -1 });
                return true;
            }
            return settings.turn_page(forward);
        }
        match s.screen {
            Screen::Home => s.turn(forward),
            Screen::SaveData => {
                s.scroll_saves(if forward { -1 } else { 1 } * save_data::ROWS as i32)
            }
            _ => s.scroll(if forward { -1 } else { 1 } * LISTED as i32),
        }
        return true;
    }
    if step == Navigate::Back {
        if s.asking.take().is_some() {
            cue::play(Cue::Back);
            return true;
        }
        // DSU typing ends first, then a settings page goes up, then the settings close.
        match &mut s.settings {
            Some(settings) if settings.typing.is_some() => {
                settings.typing = None;
                cue::play(Cue::Back);
            }
            Some(settings) if settings.page != crate::settings::Page::List => settings.back(),
            Some(_) => s.close_settings(),
            None if s.screen == Screen::Waiting => waiting::stop(s),
            None if s.screen == Screen::SaveData => s.back_from_saves(),
            None if s.screen == Screen::Folders => s.open_settings(),
            None if s.screen == Screen::Home => return false,
            None => s.show(Screen::Home),
        }
        return true;
    }
    // The menu button on a tile opens its page (Start, Remove, Rebuild).
    if step == Navigate::Menu {
        if s.screen == Screen::Home
            && s.settings.is_none()
            && let Some(n) = s.focus.focused().as_deref().and_then(focus::slot)
            && let Some(game) = n.checked_sub(1)
            && game < s.tiles.len()
        {
            s.open_game(game);
            return true;
        }
        return false;
    }
    // Past a row's last tile: the next page, at the same row's first tile (and back).
    if s.screen == Screen::Home
        && s.settings.is_none()
        && let Some(n) = s.focus.focused().as_deref().and_then(focus::slot)
    {
        let grid = s.pager.grid.get();
        let column = n % grid.per_page() % grid.cols;
        let forward = step == Navigate::Right;
        if matches!(step, Navigate::Right | Navigate::Left)
            && column == if forward { grid.cols - 1 } else { 0 }
        {
            s.turn(forward);
            return true;
        }
    }
    if s.screen == Screen::SaveData && s.scroll_from_save_row(step) {
        return true;
    }
    if focus::navigate(s, step, tx) {
        return true;
    }
    // Nothing that way (no tiles): the arrows still turn the page.
    match step {
        Navigate::Right if s.screen == Screen::Home => s.turn(true),
        Navigate::Left if s.screen == Screen::Home => s.turn(false),
        _ => return false,
    }
    true
}

pub(crate) fn control<S: 'static>(e: El, name: &str, f: impl Fn(&mut S) + 'static) -> El {
    control_tx(e, name, move |s: &mut S, _: &mut Tx| f(s))
}

/// [`control`] for a press that needs the transaction (to open a dialog, say).
pub(crate) fn control_tx<S: 'static>(
    e: El,
    name: &str,
    f: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    pressable(ui::interactive(e), name, name, f)
}

/// Everything selectable goes through here, so all of it changes the hand the same way: the
/// cursor and [`pointer`] hear of the same hover and press. `id` tells controls apart.
pub(crate) fn pressable<S: 'static>(
    e: El,
    id: &str,
    name: &str,
    f: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    pointer::register(id);
    let id = id.to_owned();
    e.role("button")
        .label(name.to_owned())
        .focusable(true)
        .cursor(crate::art::SELECT)
        .on_hover_change_any(move |inside, _| pointer::hover(&id, inside))
        .on_pressing_change_any(|down, _tx| {
            pointer::press(down);
            #[cfg(not(target_os = "macos"))]
            _tx.set_cursor(down.then_some(crate::art::PRESSED));
        })
        .on_press(move |s: &mut S, tx: &mut Tx| cue::pressed(|| f(s, tx)))
}

fn played(tile: &Tile) -> String {
    let minutes = tile.play_seconds / 60;
    let time = match (minutes / 60, minutes % 60) {
        (0, 0) if tile.play_seconds == 0 => "Not played yet".to_owned(),
        (0, 0) => "Played under a minute".to_owned(),
        (0, m) => format!("Played {m} min"),
        (h, m) => format!("Played {h} h {m} min"),
    };
    match tile.last_played.map(crate::clock::date) {
        Some(date) => format!("{time} · last {date}"),
        None => time,
    }
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    pointer::begin();
    crate::theme::follow(cx.system_dark());
    crate::theme::follow_motion(cx.system_reduced_motion());
    crate::clock::follow(cx);
    let root = motion::respect_preference(content(s, cx));
    pointer::finish();
    #[cfg(target_os = "macos")]
    let root = {
        let framed = (!cx.is_full_screen()).then(|| cx.window_size());
        s.hand.draw(root, s.art.as_ref(), framed)
    };
    root
}

fn content(s: &State, cx: &mut Cx<State>) -> El {
    s.focus.begin();
    let (w, h) = cx.window_size();
    #[cfg(not(target_arch = "wasm32"))]
    s.focus.size.set((w, h));
    let u = s.unit(w, h);
    if let Some(panel) = &s.panel {
        return el()
            .key("window")
            .w_full()
            .h_full()
            .child(screen(s, w, h, None).key("scene"))
            .child(panel.view(w, h, "", State::panel_action).key("tools"))
            .children(title_band(cx, w));
    }
    let scene = screen(s, w, h, title_band(cx, w)).key("scene");
    #[cfg(not(target_arch = "wasm32"))]
    let scene = if motion::reduced() {
        scene
    } else {
        let zoom = match s.handoff.transition {
            Transition::FadeOut { .. } => 1. + s.handoff.black.powi(2) * 0.16,
            Transition::FadeIn(_) => 1. - s.handoff.black.powi(2) * 0.055,
            _ => 1.,
        };
        scene.scale(zoom)
    };
    let mut root = el().w_full().h_full().key("window").child(scene);
    if s.screen == Screen::Home {
        root = root.children(main_screen::view(s, w, h, None));
    }
    if s.setting_up {
        root = root.child(setup::dialog(s, w, h, u));
    }
    #[cfg(not(target_arch = "wasm32"))]
    let covered = s.handoff.busy();
    #[cfg(target_arch = "wasm32")]
    let covered = false;
    // Over a dialog, whose own controls are further down. The cover between programs brings
    // its own, and the window holds one under this name.
    if !covered && (s.setting_up || s.asking.is_some()) {
        root = root.children(title_band(cx, w));
    }
    if !s.pager.held
        && let Some(ring) = s.focus.ring(u)
    {
        // Move between neighbouring controls, never fly across the screen
        // when the focused tile becomes the preview's Start button.
        let scope = match s.screen {
            Screen::Home => "grid-focus",
            Screen::Game(_) => "preview-focus",
            _ => "page-focus",
        };
        root = root.child(el().key(scope).absolute(0., 0.).size(w, h).child(ring));
    }
    #[cfg(not(target_arch = "wasm32"))]
    if covered {
        let note = match s.handoff.transition {
            Transition::Loading => Some(s.busy.as_deref().unwrap_or("Loading…")),
            // Only while the last game still writes its saves.
            Transition::FadeOut { .. } if s.handoff.black >= 1. => Some("Loading…"),
            _ => None,
        };
        let mut cover =
            handoff::cover(w, h, s.handoff.black, note).on_press(|_: &mut State, _: &mut Tx| {});
        if matches!(s.handoff.transition, Transition::Loading) {
            let u = ui::Sheet::new(w, h, 1, 172.).u;
            if !s.running && s.menu.offers(Kind::Log) {
                let pill = ui::pill("Build log", ui::PILL_W, ui::PILL_H, ui::ACTION, u)
                    .absolute((w - ui::PILL_W * u) / 2., h / 2. + 54. * u)
                    .key("build-log");
                cover = cover.child(control(pill, "Build log", |s: &mut State| {
                    s.open_panel(Kind::Log)
                }));
            }
        }
        root = root.child(cover).children(title_band(cx, w));
    }
    root
}

/// Where the window is dragged by its title bar, which macOS leaves to the scene.
fn title_band(cx: &Cx<State>, w: f32) -> Option<El> {
    (cfg!(target_os = "macos") && !cx.is_full_screen()).then(|| main_screen::drag_band(w))
}

/// `band` is [`title_band`], under the screen's own controls.
fn screen(s: &State, w: f32, h: f32, band: Option<El>) -> El {
    let u = s.unit(w, h);
    let channel = matches!(s.screen, Screen::Home | Screen::Game(_) | Screen::Waiting);
    let colors = if channel {
        ui::channel_palette()
    } else {
        ui::palette()
    };
    let mut root = ui::backdrop(el().w_full().h_full(), colors)
        .on_drop_files(|s: &mut State, files: &[std::path::PathBuf], _: &mut Tx| {
            s.add(files.to_vec())
        })
        .cursor(crate::art::NORMAL)
        .hit();
    if let Some(art) = &s.art {
        let pitch = if channel {
            [4. * grid::unit(w, h); 2]
        } else {
            [4., 3.]
        };
        root = root.child(
            el().size(w, h)
                .absolute(0., 0.)
                .key("scanlines")
                .pixels_tile(art.image(Picture::Lines).pixels(), pitch),
        );
    }
    // The tiles' own swipe would take a press on it, so there it comes after them.
    let mut band = band;
    if s.screen != Screen::Home {
        root = root.children(band.take());
    }
    match s.screen {
        Screen::Home => return channels::home(s, root, w, h, band),
        Screen::SaveData => return save_data::view(s, root, w, h),
        Screen::Options => {
            // The Menu sounds page is one scrolling list instead.
            if s.settings
                .as_ref()
                .is_none_or(|settings| settings.page != crate::settings::Page::Sounds)
            {
                root = wheel::turns(root, |s: &mut State, forward, _| {
                    if let Some(settings) = &mut s.settings {
                        settings.turn_page(forward);
                    }
                });
            }
            return root.children(crate::settings::view(s, w, h));
        }
        _ => root = wheel::lines(root, |s: &mut State, lines, _| s.scroll(lines)),
    }
    let sheet = s.sheet(w, h);
    root = sheet.strip(root);
    let press = |key: &str, name: &str, rect: [f32; 4], size: f32, f: Press| {
        let [x, y, width, height] = rect;
        let face = ui::pill(name, width / u, height / u, size, u).absolute(x, y);
        target(s, motion::page(face, 2. * u), key, rect, name, f)
    };
    let act = |key: &str, name: &str, index: usize, f: Press| {
        press(key, name, sheet.button(index), ui::ACTION, f)
    };
    let close: Press = |s, _| s.show(Screen::Home);
    match s.screen {
        Screen::Waiting => {
            if let Some(waiting) = &s.waiting {
                root = waiting::view(waiting, s, root, &sheet);
            }
        }
        Screen::Game(i) => {
            let Some(t) = s.tiles.get(i) else { return root };
            let actions = s.actions(sheet.tall);
            if actions.fresh() {
                let line = if t.kept_place {
                    "Start fresh: from power-on. Earlier place: one kept before."
                } else {
                    "Start fresh begins from power-on. Saves are kept."
                };
                root = root.child(frame::centered(
                    &[line.to_owned()],
                    ui::CAPTION,
                    w,
                    sheet.note(),
                    u,
                ));
            }
            let Actions { start, more } = actions;
            // Start comes first, so the focus lands on it.
            if let Some(name) = start {
                let key = format!("menu-{}", name.to_lowercase());
                root = root.child(press(&key, name, sheet.button(1), ui::LARGE, |s, _| {
                    let Screen::Game(i) = s.screen else { return };
                    if s.tiles.get(i).is_some_and(|t| t.needs_build) {
                        s.leave_with(|menu, key| menu.play(key));
                    } else {
                        s.start(i);
                    }
                }));
            }
            // The name over its picture over a line, in the middle of the room.
            let room = sheet.width(760.);
            let name = frame::lines(&t.name, ui::TITLE, sheet.width(1000.));
            // A long name in a narrow window is smaller as well.
            let (name, size) = if name.len() > 1 {
                (
                    frame::lines(&t.name, ui::DATE, sheet.width(1000.)),
                    ui::DATE,
                )
            } else {
                (name, ui::TITLE)
            };
            let under = match &t.unavailable {
                Some(reason) if !t.needs_build => format!("{} · {reason}", t.detail),
                _ => played(t),
            };
            let under = frame::lines(&under, ui::NOTE, room);
            let name_h = name.len() as f32 * size * 1.35;
            let art = (title::SIZE[1] as f32 / title::SIZE[0] as f32 * room + 10.).max(230.);
            let under_h = under.len() as f32 * ui::NOTE * 1.35;
            let top = sheet.top(name_h + 26. + art + 30. + under_h);
            let middle = top + (name_h + 26. + art / 2.) * u;
            root = root
                .child(frame::centered(&name, size, w, top, u))
                .child(motion::zoom(
                    title::banner(s, w, middle, u)
                        .unwrap_or_else(|| {
                            let k = (art / ui::TILE_H).min(room / ui::TILE_W);
                            channels::tile(s, i + 1, k * u, false).absolute(
                                (w - ui::TILE_W * k * u) / 2.,
                                middle - ui::TILE_H * k * u / 2.,
                            )
                        })
                        .key("preview"),
                    i + 1,
                ))
                .child(frame::centered(
                    &under,
                    ui::NOTE,
                    w,
                    top + (name_h + 26. + art + 30.) * u,
                    u,
                ))
                .child(press(
                    "menu-menu",
                    "Wii Menu",
                    sheet.button(0),
                    ui::LARGE,
                    close,
                ));
            for (n, action) in more.into_iter().enumerate() {
                let (key, name) = action.button();
                let rect = sheet.more(n);
                let [x, y, width, height] = rect;
                let face = ui::pill(name, width / u, height / u, ui::NOTE, u).absolute(x, y);
                let face = motion::page(face, 2. * u);
                root = root.child(target(s, face, key, rect, name, move |s: &mut State, _| {
                    action.does(s)
                }));
            }
            if s.asking.is_some() {
                root = root.child(frame::question(
                    s,
                    [w, h],
                    u,
                    (
                        Glyph::Cross,
                        &format!("Remove {}?", t.name),
                        "It leaves the Wii Menu and its build is deleted. Your saves are kept.",
                    ),
                    [
                        (
                            "menu-keep".into(),
                            "Keep",
                            Box::new(|s, _| {
                                s.asking = None;
                                cue::play(Cue::Back);
                            }),
                        ),
                        (
                            "menu-remove-now".into(),
                            "Remove",
                            Box::new(|s, _| {
                                s.asking = None;
                                s.leave_with(|menu, key| menu.remove(key));
                            }),
                        ),
                    ],
                ));
            }
        }
        Screen::Messages => {
            let messages: Vec<&str> = s.messages.iter().rev().map(String::as_str).collect();
            root = root
                .children(cards(
                    s,
                    &sheet,
                    "Message board",
                    (Glyph::Letter, &messages),
                    "No messages. News about your games shows up here.",
                    None,
                ))
                .child(act("menu-menu", "Wii Menu", 0, close));
            if s.menu.offers(Kind::Log) {
                root = root.child(act("menu-build-log", "Build log", 1, |s, _| {
                    s.open_panel(Kind::Log)
                }));
            }
        }
        Screen::Folders => {
            let folders = s.menu.folders();
            let cards_of: Vec<String> = folders.iter().map(|path| folder_card(path)).collect();
            let cards_of: Vec<&str> = cards_of.iter().map(String::as_str).collect();
            let owned = s.menu.has_folders();
            // The strip comes first, so the focus does not start on a Remove.
            root = root.child(act("menu-options", "Options", 0, |s, _| s.open_settings()));
            if owned {
                root = root.child(act("menu-add-folder", "Add folder", 1, |_, tx| {
                    let options = rune::FileDialogOptions {
                        title: "Add a games folder".into(),
                        ..Default::default()
                    };
                    tx.open_folder(options, |s: &mut State, result, _| match result {
                        Ok(Some(folder)) => s.add_folder(folder),
                        Ok(None) => {}
                        Err(error) => s.note(error.to_string()),
                    });
                }));
            }
            root = root.children(cards(
                s,
                &sheet,
                "Games folders",
                (Glyph::Drawer, &cards_of),
                if owned {
                    "No folders yet. Add one, and every game in it shows up in the Wii Menu."
                } else {
                    "No folders."
                },
                owned.then_some(State::ask_folder as fn(&mut State, usize)),
            ));
            if let Some(n) = s.asking
                && let Some(folder) = folders.get(n)
            {
                let name = folder_card(folder);
                let name = name.lines().next().unwrap_or_default();
                root = root.child(frame::question(
                    s,
                    [w, h],
                    u,
                    (
                        Glyph::Drawer,
                        &format!("Remove {name}?"),
                        "Alchemii stops looking in this folder. Games that are ready to play \
                         stay in the Wii Menu, and no files are deleted.",
                    ),
                    [
                        (
                            "folder-keep".into(),
                            "Keep",
                            Box::new(|s, _| {
                                s.asking = None;
                                cue::play(Cue::Back);
                            }),
                        ),
                        (
                            "folder-remove-now".into(),
                            "Remove",
                            Box::new(move |s, _| s.remove_folder(n)),
                        ),
                    ],
                ));
            }
        }
        Screen::Home | Screen::Options | Screen::SaveData => unreachable!(),
    }
    root
}

type Press = fn(&mut State, &mut Tx);

/// A folder's name over the place it is in.
fn folder_card(path: &str) -> String {
    let path = std::path::Path::new(path);
    match (path.file_name(), path.parent()) {
        (Some(name), Some(parent)) => {
            format!("{}\n{}", name.to_string_lossy(), parent.display())
        }
        _ => path.display().to_string(),
    }
}

/// A page of short texts, a card for each, under its title. A second line of a text is quieter
/// and says where that is. Each has a Remove button where
/// `remove` is what that does.
fn cards(
    s: &State,
    sheet: &ui::Sheet,
    title: &str,
    (icon, texts): (Glyph, &[&str]),
    none: &str,
    remove: Option<fn(&mut State, usize)>,
) -> Vec<El> {
    let u = sheet.u;
    // Three lines of text in a tall window, two in a wide one.
    let (card, size) = if sheet.tall {
        (92., 19.)
    } else {
        (72., ui::NOTE)
    };
    let step = card + 10.;
    const HEAD: f32 = ui::TITLE * 1.35 + 22.;
    // A tall window has the scroll buttons under the list.
    let foot = if sheet.tall { 62. } else { 0. };
    let top = sheet.top(HEAD + LISTED as f32 * step - 10. + foot);
    let mut parts = vec![frame::centered(
        &[title.to_owned()],
        ui::TITLE,
        sheet.w,
        top,
        u,
    )];
    if texts.is_empty() {
        parts.extend(frame::nothing(sheet, icon, none, top + HEAD * u));
        return parts;
    }
    let width = sheet.list();
    let button = [124., 44.];
    let room = width - 84. - 24. - if remove.is_some() { button[0] } else { 0. };
    for (n, text) in texts.iter().skip(s.listed).take(LISTED).enumerate() {
        let rect = sheet.rect(-width / 2., top + (HEAD + n as f32 * step) * u, width, card);
        let mut size = size;
        let mut lines = frame::lines(text, size, room);
        if lines.len() as f32 * size * 1.25 > card - 12. {
            size = 17.;
            lines = frame::lines(text, size, room);
            lines.truncate(3);
        }
        let quiet = text.split_once('\n');
        if let Some((name, place)) = quiet {
            lines = vec![name.to_owned(), place.to_owned()];
        }
        let height = lines.len() as f32 * size * 1.25;
        let mut face = frame::place(ui::tray(el().key(format!("card-{n}")), u), rect)
            .radius(ui::CARD_RADIUS * u)
            .child(frame::badge(icon, 44., u).absolute(22. * u, (card - 44.) / 2. * u));
        for (i, line) in lines.iter().enumerate() {
            let line = if quiet.is_some() && i > 0 {
                frame::muted(line, ui::CAPTION, u)
            } else {
                frame::ink(line, size, u)
            };
            face = face.child(
                line.max_w(room * u)
                    .truncate()
                    .absolute(84. * u, ((card - height) / 2. + i as f32 * size * 1.25) * u),
            );
        }
        parts.push(face);
        if let Some(remove) = remove {
            let at = s.listed + n;
            let spot = [
                rect[0] + (width - button[0] - 14.) * u,
                rect[1] + (card - button[1]) / 2. * u,
                button[0] * u,
                button[1] * u,
            ];
            let [x, y, ..] = spot;
            let face = ui::pill("Remove", button[0], button[1], 19., u).absolute(x, y);
            let name = format!("Remove {text}");
            parts.push(target(
                s,
                face,
                format!("folder-remove-{at}"),
                spot,
                &name,
                move |s: &mut State, _: &mut Tx| remove(s, at),
            ));
        }
    }
    parts.extend(frame::scrollers(
        s,
        u,
        scroll_spots(sheet, width, top + HEAD * u, LISTED as f32 * step - 10.),
        [s.listed > 0, s.listed + LISTED < texts.len()],
        State::scroll,
    ));
    parts
}

/// Where the two scroll buttons of a list stand: beside it, or under it in a tall window. The
/// list is `width` by `height` units, from `top` in points.
fn scroll_spots(sheet: &ui::Sheet, width: f32, top: f32, height: f32) -> [[f32; 4]; 2] {
    if sheet.tall {
        let y = top + (height + 12.) * sheet.u;
        [sheet.rect(-100., y, 92., 50.), sheet.rect(8., y, 92., 50.)]
    } else {
        let (x, middle) = (width / 2. + 12., top + height / 2. * sheet.u);
        [
            sheet.rect(x, middle - 56. * sheet.u, 48., 48.),
            sheet.rect(x, middle + 8. * sheet.u, 48., 48.),
        ]
    }
}
