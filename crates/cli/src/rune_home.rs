//! The Rune home menu (docs/rune-gui-rust.md, slice 3): `alchemii home` in GUI builds.
//!
//! [`crate::home::Home`] keeps the builds, launches and handovers; this module feeds the
//! menu its tiles: one per game with a working play build, plus a building tile for each disc
//! found in the games folders (or added) that is still being built in the background, with
//! play time from `play-time.json` and the menu's own preferences in `menu.json`.

use crate::covers::Covers;
use crate::home::{Home, Result, View};
use crate::library;
use alchemii_disc::Disc;
use alchemii_gui::Title;
use alchemii_gui_rune::handoff::{DIRECTORY_ENV, FRAME_ENV, Handoff, WindowFrame};
use alchemii_gui_rune::main_screen::{MainScreen, WiiMenu};
use alchemii_gui_rune::menu::{
    self, GameWindow, Menu, Notice, Poll, Tile, save_data as save_page, title,
};
use alchemii_gui_rune::panels::{Action, Content, Kind, Pad};
use alchemii_gui_rune::{controllers, overlay, settings};
use alchemii_runtime::desktop::{HOME_TITLE, dsu, ending, save_data, wii_menu};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
};

/// File extensions the builder reads.
const EXTENSIONS: [&str; 10] = [
    "iso", "gcm", "rvz", "wia", "wbfs", "ciso", "gcz", "tgc", "nfs", "wad",
];

#[derive(Default, Deserialize, Serialize)]
struct Prefs {
    #[serde(default)]
    folders: Vec<PathBuf>,
    /// The clock follows the system now; kept in the file and in backups, which builds from
    /// before that ask for.
    #[serde(default)]
    clock_24h: bool,
    /// Game files added one by one (the add-game tile or a drop).
    #[serde(default)]
    files: Vec<PathBuf>,
    /// Discs in the games folders that the player removed from the menu.
    #[serde(default)]
    hidden: Vec<PathBuf>,
    /// The main screen the player chose last.
    #[serde(default)]
    main_screen: MainScreen,
    /// The disc in the Wii Menu's drive.
    #[serde(default)]
    drive: crate::drive::Choice,
}

impl Prefs {
    fn read(root: &Path) -> Prefs {
        fs::read(root.join("menu.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn write(&self, root: &Path) -> Result<()> {
        fs::create_dir_all(root)?;
        alchemii_runtime::desktop::write_host_file(
            &root.join("menu.json"),
            &serde_json::to_vec_pretty(self)?,
        )?;
        Ok(())
    }

    fn add_folder(&mut self, folder: &Path) -> Result<()> {
        let folder = folder.canonicalize()?;
        if !folder.is_dir() {
            return Err(format!("{} is not a folder", folder.display()).into());
        }
        if !self.folders.contains(&folder) {
            self.folders.push(folder);
        }
        Ok(())
    }

    /// Whether the menu finds `source` in a folder it scans, or it was added by itself.
    fn finds(&self, source: &Path) -> bool {
        self.files.iter().any(|file| file == source)
            || self
                .folders
                .iter()
                .any(|folder| source.parent() == Some(folder))
    }

    /// Forgets the folder at `index`, and which of its games were removed from the menu: they
    /// are back if the folder is.
    fn remove_folder(&mut self, index: usize) {
        if index < self.folders.len() {
            let folder = self.folders.remove(index);
            let hidden = std::mem::take(&mut self.hidden);
            self.hidden = hidden
                .into_iter()
                .filter(|disc| !disc.starts_with(&folder) || self.finds(disc))
                .collect();
        }
    }
}

/// Adds a games folder for the menu to scan (`alchemii home --folder <dir>`).
pub(crate) fn add_folder(root: &Path, folder: &Path) -> Result<()> {
    let mut prefs = Prefs::read(root);
    prefs.add_folder(folder)?;
    prefs.write(root)
}

/// What the home logic reports, kept for the menu's next poll.
#[derive(Default)]
struct RuneView {
    titles: Vec<Title>,
    changed: bool,
    messages: Vec<String>,
    log: Vec<String>,
    frame: Option<WindowFrame>,
    handoff: Option<Handoff>,
    notice: Option<Notice>,
    /// A game needs a new build ([`View::retired`]).
    retired: bool,
}

/// `line` in the pieces a page of small text shows.
pub(crate) fn wrapped(line: &str) -> Vec<String> {
    line.chars()
        .collect::<Vec<_>>()
        .chunks(78)
        .map(|chunk| chunk.iter().collect())
        .collect()
}

impl View for RuneView {
    fn library(&mut self, titles: Vec<Title>, _: &Value) -> Result<()> {
        self.titles = titles;
        self.changed = true;
        Ok(())
    }

    fn message(&mut self, text: String) {
        self.messages.push(text);
    }

    fn notice(&mut self, notice: Notice) {
        self.notice = Some(notice);
    }

    fn retired(&mut self) {
        self.retired = true;
    }

    fn shown(&self) -> bool {
        self.handoff.as_ref().is_some_and(Handoff::game_presented)
    }

    fn disc_chosen(&self) -> Option<usize> {
        self.handoff.as_ref()?.disc_chosen()
    }

    fn main_chosen(&self) -> Option<MainScreen> {
        self.handoff.as_ref()?.main_chosen()
    }

    fn log(&mut self, log: String, _: bool, _: usize) {
        self.changed |= self.log.is_empty() && !log.is_empty();
        self.log = log.lines().flat_map(wrapped).collect();
    }

    fn show(&mut self, _: bool) {}

    fn changed(&mut self) {
        self.changed = true;
    }

    fn configure_launch(
        &mut self,
        command: &mut std::process::Command,
        session: &crate::launcher::Session,
    ) -> Result<()> {
        let handoff = session.window_handoff();
        handoff.clear()?;
        command.env(DIRECTORY_ENV, handoff.directory());
        if let Some(frame) = self.frame {
            command.env(FRAME_ENV, serde_json::to_string(&frame)?);
        } else {
            command.env_remove(FRAME_ENV);
        }
        self.handoff = Some(handoff);
        Ok(())
    }

    fn center(&self) -> Option<[f64; 2]> {
        None
    }
}

/// A disc in a games folder, or a library source, that may need a build.
struct Scanned {
    /// `library::group_key`: one tile per game.
    group: String,
    source: PathBuf,
    name: String,
    code: String,
    detail: String,
    banner: Option<Vec<u8>>,
    identity: String,
}

/// How long the menu looks around the network for a silent phone.
const PHONE_SEARCH: std::time::Duration = std::time::Duration::from_secs(60);

struct RuneMenu {
    home: Home<RuneView>,
    prefs: Prefs,
    save_undo: Option<save_data::Undo>,
    scanned: Vec<Scanned>,
    scan: Option<mpsc::Receiver<(Vec<Scanned>, Vec<String>)>>,
    covers: Covers,
    /// The display back end's capabilities, probed when the settings first open.
    capabilities: Option<alchemii_gui::display::Capabilities>,
    /// Listens to the saved DSU servers while the settings menu's DSU pages show.
    dsu: Option<dsu::DsuManager>,
    /// The phones as the menu's controllers, and where one pointed last.
    phones: alchemii_runtime::desktop::host::MenuPhones,
    phone_point: Option<Option<[f32; 2]>>,
    /// When a phone last sent something here, or the menu began to wait for one.
    phone_seen: std::time::Instant,
    /// The saved phones could not be read; the reason was printed.
    dsu_failed: bool,
    /// Opened on the first poll; None inside once controllers turned out unavailable.
    pads: Option<Option<alchemii_runtime::desktop::host::MenuPads>>,
    /// The game has stopped, and its process may still be writing.
    over: bool,
    /// The app starts afresh once the menu has closed.
    restart: std::rc::Rc<std::cell::Cell<bool>>,
    /// How far adding the Wii Menu is, while it has no build.
    wii_menu: WiiMenu,
    /// The tile key that starts it, as of the last [`Menu::tiles`].
    wii_menu_key: Option<String>,
    adding: Adding,
}

/// What happens for the Wii Menu apart from the menu's own thread.
#[derive(Default)]
enum Adding {
    #[default]
    Nothing,
    Search(mpsc::Receiver<std::result::Result<Option<wii_menu::Found>, String>>),
    /// What the search found, until the player says yes.
    Found(wii_menu::Found),
    Install {
        done: mpsc::Receiver<std::result::Result<Vec<String>, String>>,
        /// In percent.
        progress: Arc<AtomicU32>,
    },
}

/// The window can close while the last game is still writing. Its saves and its play time are
/// this menu's to wait for.
impl Drop for RuneMenu {
    fn drop(&mut self) {
        let over = |handoff: &Handoff| handoff.returning().is_some();
        if self.home.view.handoff.as_ref().is_some_and(over)
            && let Err(error) = self.home.wait()
        {
            eprintln!("{error}");
        }
    }
}

impl RuneMenu {
    fn new(mut home: Home<RuneView>, root: &Path) -> Self {
        let prefs = Prefs::read(root);
        home.main = prefs.main_screen;
        home.drive = prefs.drive.clone();
        RuneMenu {
            home,
            prefs,
            save_undo: None,
            scanned: Vec::new(),
            scan: None,
            covers: Covers::new(root),
            capabilities: None,
            dsu: None,
            phones: Default::default(),
            phone_point: None,
            phone_seen: std::time::Instant::now(),
            dsu_failed: false,
            pads: None,
            over: false,
            wii_menu: WiiMenu::Unknown,
            wii_menu_key: None,
            adding: Adding::Nothing,
            restart: Default::default(),
        }
    }

    /// Save files and settings belong to a game until its process ends.
    fn at_rest(&self) -> std::result::Result<(), String> {
        match (self.home.running(), self.over) {
            (false, _) => Ok(()),
            (true, false) => Err("Close the game first.".into()),
            (true, true) => Err("The last game is still saving. Try again in a moment.".into()),
        }
    }

    fn load_dsu(&mut self) {
        if self.dsu.is_some() {
            return;
        }
        self.phone_seen = std::time::Instant::now();
        match dsu::DsuManager::load(self.home.explicit_config()) {
            Ok(manager) => {
                self.dsu = Some(manager);
                self.dsu_failed = false;
            }
            Err(error) => {
                if !std::mem::replace(&mut self.dsu_failed, true) {
                    eprintln!("DSU: {error}");
                }
            }
        }
    }

    /// The saved phones move through the menu like any controller (spec 06c section 4).
    fn phone_steps(&mut self) -> Vec<alchemii_runtime::desktop::host::Navigate> {
        if !self.dsu_failed {
            self.load_dsu();
        }
        let Some(dsu) = &mut self.dsu else {
            return Vec::new();
        };
        let now = std::time::Instant::now();
        if dsu.any_live() {
            self.phone_seen = now;
        }
        // A phone that is switched off is not looked for all day: at the same address it comes
        // back by itself.
        if now.duration_since(self.phone_seen) < PHONE_SEARCH {
            dsu.tick();
        }
        let (steps, point) = self.phones.poll(dsu, now);
        if point.is_some() {
            self.phone_point = point;
        }
        steps
    }

    fn start_scan(&mut self) {
        let folders = self.prefs.folders.clone();
        let files = self.prefs.files.clone();
        let hidden = self.prefs.hidden.clone();
        let (send, receive) = mpsc::channel();
        self.scan = Some(receive);
        std::thread::spawn(move || {
            send.send(scan(&folders, &files, &hidden)).ok();
        });
    }

    /// The games with a working build, by `library::group_key`.
    fn ready(&self) -> BTreeSet<String> {
        self.home
            .view
            .titles
            .iter()
            .filter_map(|title| title.key.strip_prefix("game:").map(str::to_owned))
            .collect()
    }

    /// Queues a background play build for every game without a working one: discs in the
    /// folders and added files, and library games whose build is from another version.
    fn schedule(&mut self) {
        let mut ready = self.ready();
        let entries = library::read(&self.home.root).unwrap_or_default();
        let mut stale = Vec::new();
        for entry in &entries {
            if entry.window
                && entry.source.exists()
                && !self.scanned.iter().any(|disc| disc.source == entry.source)
                && !stale
                    .iter()
                    .any(|disc: &Scanned| disc.source == entry.source)
            {
                let text = entry.banner.text(Some(1));
                stale.push(Scanned {
                    group: library::group_key(&entry.identity),
                    source: entry.source.clone(),
                    name: if text.name.is_empty() {
                        entry.fallback_name()
                    } else {
                        text.name.clone()
                    },
                    code: entry.code.clone(),
                    detail: format!("{} · {}", entry.platform.label(), entry.code),
                    banner: entry.banner.rgba.clone(),
                    identity: library::identity_key(&entry.identity),
                });
            }
        }
        self.scanned.extend(stale);
        for disc in &self.scanned {
            if ready.insert(disc.group.clone()) && !self.home.failed.contains_key(&disc.source) {
                self.home.build_in_background(disc.source.clone(), false);
            }
        }
    }

    /// Forgets a source file, and keeps a folder's copy from coming back on the next scan.
    fn forget(&mut self, source: PathBuf) {
        self.prefs.files.retain(|path| *path != source);
        self.scanned.retain(|disc| disc.source != source);
        if self
            .prefs
            .folders
            .iter()
            .any(|folder| source.starts_with(folder))
            && !self.prefs.hidden.contains(&source)
        {
            self.prefs.hidden.push(source);
        }
    }

    /// Looks for the newest Wii Menu on the disc at `place`, or on the discs in that folder.
    fn search(&mut self, place: PathBuf) {
        let root = self.home.root.clone();
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let mut found = Vec::new();
            let mut problem = None;
            let one = !place.is_dir();
            let discs = if one {
                BTreeSet::from([place])
            } else {
                files_in(&place)
            };
            for disc in discs {
                match wii_menu::on_disc(&disc) {
                    Ok(menu) => found.extend(menu),
                    Err(error) => {
                        eprintln!("Wii Menu: {}: {error}", disc.display());
                        problem = Some(error);
                    }
                }
            }
            let best = wii_menu::best(found, wii_menu::region_set(&root));
            let result = match (best, problem) {
                // The one disc the player chose.
                (None, Some(error)) if one => Err(error),
                (best, _) => Ok(best),
            };
            let _ = send.send(result);
        });
        self.wii_menu = WiiMenu::Looking;
        self.adding = Adding::Search(receive);
    }

    /// What the player reads about the Wii Menu that was found.
    fn describe(&self, found: &wii_menu::Found) -> WiiMenu {
        let disc = self
            .scanned
            .iter()
            .find(|disc| disc.source == found.disc)
            .map(|disc| disc.name.split_whitespace().collect::<Vec<_>>().join(" "))
            .or_else(|| Some(found.disc.file_stem()?.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let note = match wii_menu::region_set(&self.home.root) {
            Some(set) if set != found.region => format!(
                "It is for {}. Your Wii is set to {} and changes with it. ",
                wii_menu::region_name(found.region),
                wii_menu::region_name(set),
            ),
            _ => String::new(),
        };
        WiiMenu::Found { disc, note }
    }

    /// Takes what the search or the installation came to, and follows the build after it.
    fn follow_wii_menu(&mut self) {
        let source = alchemii_disc::installed::title_record(&self.home.root, HOME_TITLE);
        let failed = |reason| WiiMenu::Failed {
            reason,
            installed: false,
        };
        match &self.adding {
            Adding::Search(result) => match result.try_recv() {
                Ok(Ok(Some(found))) => {
                    self.wii_menu = self.describe(&found);
                    self.adding = Adding::Found(found);
                }
                Ok(Ok(None)) => {
                    self.wii_menu = WiiMenu::Missing;
                    self.adding = Adding::Nothing;
                }
                Ok(Err(error)) => {
                    self.wii_menu = failed(format!("The disc can’t be read. {error}"));
                    self.adding = Adding::Nothing;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.wii_menu = failed("The search stopped.".into());
                    self.adding = Adding::Nothing;
                }
            },
            Adding::Install { done, progress } => match done.try_recv() {
                Ok(Ok(notes)) => {
                    for note in notes {
                        eprintln!("Wii Menu: {note}");
                    }
                    self.adding = Adding::Nothing;
                    self.home.failed.remove(&source);
                    self.home.build_in_background(source.clone(), false);
                }
                Ok(Err(error)) => {
                    self.wii_menu = failed(error);
                    self.adding = Adding::Nothing;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.wii_menu = WiiMenu::Installing {
                        stage: "Copying it from the disc".into(),
                        progress: Some(progress.load(Ordering::Relaxed) as f32 / 100.),
                    };
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.wii_menu = failed("The installation stopped.".into());
                    self.adding = Adding::Nothing;
                }
            },
            Adding::Nothing | Adding::Found(_) => {}
        }
        // Its build, which may have begun in an earlier run of the app.
        if let Some((stage, progress)) = self.home.stage(&source) {
            self.wii_menu = WiiMenu::Installing { stage, progress };
        } else if self.home.failed.contains_key(&source) {
            self.wii_menu = WiiMenu::Failed {
                reason: "Its files are here, but its build failed.".into(),
                installed: true,
            };
        } else if self.wii_menu == WiiMenu::Unknown && source.is_file() {
            self.wii_menu = WiiMenu::Installed;
        }
    }

    /// The tile key of the Wii Menu once it can start.
    fn wii_menu_key(&self) -> Option<String> {
        let entry = self.home.wii_menu()?;
        Some(format!("game:{}", library::group_key(&entry.identity)))
    }

    fn save_prefs(&mut self) -> std::result::Result<(), String> {
        self.prefs
            .write(&self.home.root)
            .map_err(|error| error.to_string())
    }
}

fn usable(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()))
}

/// The game files in a folder.
fn files_in(folder: &Path) -> BTreeSet<PathBuf> {
    let files = fs::read_dir(folder).into_iter().flatten().flatten();
    files
        .map(|entry| entry.path())
        .filter(|path| usable(path))
        .filter_map(|path| path.canonicalize().ok())
        .collect()
}

/// The discs in the folders plus the added files, and why added files couldn't be read.
fn scan(folders: &[PathBuf], added: &[PathBuf], hidden: &[PathBuf]) -> (Vec<Scanned>, Vec<String>) {
    let mut files: BTreeSet<PathBuf> = added.iter().cloned().collect();
    for folder in folders {
        files.extend(files_in(folder).into_iter().filter(|p| !hidden.contains(p)));
    }
    let mut errors = Vec::new();
    let found = files
        .into_iter()
        .filter_map(|source| {
            let mut disc = match Disc::open(&source) {
                Ok(disc) => disc,
                Err(error) => {
                    if added.contains(&source) {
                        errors.push(format!("{}: {error}", source.display()));
                    }
                    return None;
                }
            };
            let (code, platform, banner) = library::describe(&mut disc, Some(1));
            let file = source.file_stem()?.to_string_lossy().into_owned();
            Some(Scanned {
                name: if banner.default.name.is_empty() {
                    file
                } else {
                    banner.default.name.clone()
                },
                detail: format!("{} · {code}", platform.label()),
                code,
                banner: banner.rgba,
                identity: library::identity_key(&disc.identity),
                group: library::group_key(&disc.identity),
                source,
            })
        })
        .collect();
    (found, errors)
}

/// The game a state directory belongs to; the hash plays no part in its name.
fn state_identity(identity: &alchemii_disc::Identity) -> alchemii_runtime::states::GameIdentity {
    alchemii_runtime::states::GameIdentity {
        identifier: identity.identifier.clone(),
        number: identity.disc_number,
        revision: identity.revision,
        dol_hash: String::new(),
    }
}

fn states_in(directory: &Path) -> bool {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            entry.path().extension().is_some_and(|ext| ext == "ppstate")
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
}

fn library_has_states(root: &Path) -> bool {
    fs::read_dir(root.join("states"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| states_in(&entry.path()))
}

fn save_has_states(root: &Path, id: save_data::Id) -> bool {
    let matches = |identifier: &str| match id {
        save_data::Id::Wii(title) => {
            let prefix = (title as u32).to_be_bytes();
            identifier.eq_ignore_ascii_case(&format!("{title:016x}"))
                || (identifier.len() == 6
                    && identifier.is_ascii()
                    && identifier.as_bytes().starts_with(&prefix))
        }
        save_data::Id::GameCube { code, .. } => identifier.as_bytes() == code,
        save_data::Id::Miis => false,
    };
    fs::read_dir(root.join("states"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return false;
            };
            let identifier = name
                .rsplit_once('-')
                .map_or(name, |(identifier, _)| identifier);
            matches(identifier) && states_in(&entry.path())
        })
}

impl Menu for RuneMenu {
    fn offers(&self, kind: Kind) -> bool {
        match kind {
            Kind::Storage => true,
            Kind::Pads => self.pads.as_ref().is_some_and(Option::is_some),
            Kind::Log => !self.home.view.log.is_empty(),
            Kind::Dsu(server, slot) => self.dsu.as_ref().is_some_and(|dsu| {
                !dsu.overridden_by_config()
                    && dsu
                        .preferences()
                        .active_slots
                        .get(server)
                        .is_some_and(|slots| slots.get(slot) == Some(&true))
            }),
            _ => false,
        }
    }

    fn panel(&mut self, kind: Kind) -> std::result::Result<Content, String> {
        Ok(match kind {
            Kind::Storage => Content::Storage {
                persistent: true,
                restart: false,
            },
            Kind::Log => Content::Log(self.home.view.log.clone()),
            Kind::Dsu(server, slot) => Content::Dsu {
                touch: self
                    .dsu
                    .as_ref()
                    .and_then(|dsu| dsu.active_touch_position(server, slot)),
            },
            Kind::Pads => {
                let pads = self
                    .pads
                    .as_mut()
                    .and_then(Option::as_mut)
                    .ok_or("Gamepads unavailable.")?;
                let (prompt, message) = pads.learning();
                let devices = pads
                    .unmapped()
                    .into_iter()
                    .map(|(slot, name, learned)| Pad {
                        slot,
                        name,
                        learned,
                    })
                    .collect();
                Content::Pads {
                    devices,
                    prompt,
                    message,
                }
            }
            _ => return Err("Page unavailable.".into()),
        })
    }

    fn panel_action(&mut self, kind: Kind, action: Action) -> std::result::Result<String, String> {
        if let Kind::Dsu(server, slot) = kind {
            let dsu = self.dsu.as_mut().ok_or("No DSU server.")?;
            return match action {
                Action::MotionSign => dsu
                    .calibrate_motion(server, slot)
                    .map(|sign| format!("Motion sign saved   ·   {sign:+}")),
                Action::Bounds(a, b) => dsu
                    .calibrate_touch_corners(server, slot, a, b)
                    .map(|_| "Touch bounds saved.".into()),
                _ => Err("Action unavailable.".into()),
            };
        }
        let pads = self
            .pads
            .as_mut()
            .and_then(Option::as_mut)
            .ok_or("Gamepads unavailable.")?;
        match action {
            Action::Learn(id) => pads.learn(id)?,
            Action::Forget(id) => pads.forget(id)?,
            Action::Skip => pads.skip(),
            Action::Cancel => pads.cancel(),
            _ => return Err("Action unavailable.".into()),
        }
        Ok(String::new())
    }

    fn storage_dialog(&self) -> bool {
        true
    }

    fn storage_file(&mut self, import: bool, path: &Path) -> std::result::Result<(), String> {
        self.at_rest()?;
        let root = self.home.root.clone();
        let settings = self.home.settings().map_err(|e| e.to_string())?;
        let config = serde_json::json!({"clock_24h": self.prefs.clock_24h, "settings": settings});
        if import {
            save_data::import(&root, path, config, |config| {
                let clock = config["clock_24h"]
                    .as_bool()
                    .ok_or("Invalid clock setting.")?;
                let object = config["settings"]
                    .as_object()
                    .ok_or("Invalid configuration.")?;
                self.home
                    .edit_settings(|settings| settings.clone_from(object))
                    .map_err(|e| e.to_string())?;
                self.prefs.clock_24h = clock;
                self.prefs.write(&root).map_err(|e| e.to_string())
            })?;
            self.save_undo = None;
            self.dsu = None;
            self.pads = None;
            if let Err(error) = self.home.show_library() {
                self.home.view.message(error.to_string());
            }
            Ok(())
        } else {
            save_data::export(&root, config, path)
        }
    }

    fn save_list(&mut self) -> std::result::Result<Option<save_page::List>, String> {
        let root = &self.home.root;
        let data = save_data::list(root).map_err(|error| error.to_string())?;
        let games = library::read(root).unwrap_or_default();
        let language = self
            .home
            .settings()
            .ok()
            .and_then(|settings| settings["language"].as_u64())
            .and_then(|value| u8::try_from(value).ok());
        let entries = data
            .entries
            .into_iter()
            .map(|entry| {
                let (platform, game, fallback_game, fallback_name) = match entry.id {
                    save_data::Id::Wii(title) => (
                        save_page::Platform::Wii,
                        games
                            .iter()
                            .filter(|game| game.title == Some(title))
                            .max_by_key(|game| game.built),
                        format!("Wii title {title:016X}"),
                        None,
                    ),
                    save_data::Id::GameCube { code, file_name } => {
                        let code = std::str::from_utf8(&code).unwrap_or("GameCube");
                        let file_name = file_name
                            .split(|&byte| byte == 0)
                            .next()
                            .and_then(|name| std::str::from_utf8(name).ok())
                            .filter(|name| !name.is_empty() && !name.chars().any(char::is_control));
                        (
                            save_page::Platform::GameCube,
                            games
                                .iter()
                                .filter(|game| game.code == code)
                                .max_by_key(|game| game.built),
                            code.to_owned(),
                            file_name.map(str::to_owned),
                        )
                    }
                    save_data::Id::Miis => (
                        save_page::Platform::Wii,
                        None,
                        "Wii system data".into(),
                        Some("Miis".into()),
                    ),
                };
                let game_name = game.and_then(|game| {
                    let banner = game.banner.text(Some(language.unwrap_or(1)));
                    [&banner.full_name, &banner.name, &game.code]
                        .into_iter()
                        .find(|name| !name.trim().is_empty())
                        .cloned()
                });
                let name = entry
                    .name
                    .or_else(|| game_name.clone())
                    .or(fallback_name)
                    .unwrap_or_else(|| fallback_game.clone());
                let game_name = game_name.unwrap_or(fallback_game);
                let icon = entry
                    .picture
                    .map(|picture| {
                        save_page::Icon::new(picture.width, picture.height, picture.rgba)
                    })
                    .or_else(|| {
                        game.and_then(|game| {
                            game.banner
                                .rgba
                                .as_ref()
                                .filter(|rgba| rgba.len() == 96 * 32 * 4)
                                .map(|rgba| save_page::Icon::new(96, 32, rgba.clone()))
                                .or_else(|| {
                                    self.covers.get(&game.code).map(|picture| {
                                        save_page::Icon::new(
                                            alchemii_gui_rune::cover::SIZE[0] as u32,
                                            alchemii_gui_rune::cover::SIZE[1] as u32,
                                            picture.still.clone(),
                                        )
                                    })
                                })
                        })
                    });
                let has_states = game.is_some_and(|game| {
                    let identity = state_identity(&game.identity);
                    states_in(&root.join("states").join(identity.directory()))
                }) || save_has_states(root, entry.id);
                Ok(save_page::Entry {
                    id: serde_json::to_string(&entry.id).map_err(|error| error.to_string())?,
                    name,
                    game: game_name,
                    icon,
                    size: entry.size,
                    changed: entry.changed,
                    platform,
                    detail: None,
                    has_states,
                })
            })
            .collect::<std::result::Result<Vec<_>, String>>()?;
        Ok(Some(save_page::List {
            entries,
            free_blocks: data.free_blocks,
            card_notice: data.card_notice,
            has_states: library_has_states(root),
        }))
    }

    fn backup_save(&mut self, id: &str, path: &Path) -> std::result::Result<(), String> {
        self.at_rest()?;
        let id = serde_json::from_str(id).map_err(|error| error.to_string())?;
        save_data::export_one(&self.home.root, id, path)
    }

    fn restore_save(&mut self, id: &str, path: &Path) -> std::result::Result<(), String> {
        self.at_rest()?;
        let id = serde_json::from_str(id).map_err(|error| error.to_string())?;
        self.save_undo = Some(save_data::restore_one(&self.home.root, id, path)?);
        Ok(())
    }

    fn delete_save(&mut self, id: &str) -> std::result::Result<(), String> {
        self.at_rest()?;
        let id = serde_json::from_str(id).map_err(|error| error.to_string())?;
        self.save_undo = Some(save_data::delete_one(&self.home.root, id)?);
        Ok(())
    }

    fn undo_save(&mut self) -> std::result::Result<(), String> {
        self.at_rest()?;
        let undo = self
            .save_undo
            .as_ref()
            .ok_or("There is no change to undo.")?;
        save_data::undo_one(&self.home.root, undo)?;
        self.save_undo = None;
        Ok(())
    }

    fn earlier_saves(&mut self) -> std::result::Result<Vec<save_page::EarlierCopy>, String> {
        let copies =
            save_data::earlier_copies(&self.home.root).map_err(|error| error.to_string())?;
        Ok(copies
            .into_iter()
            .map(|copy| save_page::EarlierCopy {
                path: copy.path,
                changed: copy.changed,
            })
            .collect())
    }

    fn tiles(&mut self) -> Vec<Tile> {
        let root = self.home.root.clone();
        let times = library::play_times(&root).unwrap_or_default();
        let entries = library::read(&root).unwrap_or_default();
        let ready = self.ready();
        // The Wii Menu is a main screen, not a game.
        let menus: BTreeSet<String> = entries
            .iter()
            .filter(|entry| entry.title == Some(HOME_TITLE))
            .map(|entry| format!("game:{}", library::group_key(&entry.identity)))
            .collect();
        self.wii_menu_key = self.wii_menu_key();
        let menu_record = alchemii_disc::installed::title_record(&root, HOME_TITLE);
        let games = entries.iter().filter(|entry| entry.banner.rgba.is_none());
        let discs = self.scanned.iter().filter(|disc| disc.banner.is_none());
        self.covers.want(
            games
                .map(|entry| (entry.code.as_str(), entry.source.as_path()))
                .chain(discs.map(|disc| (disc.code.as_str(), disc.source.as_path()))),
        );
        let picture = |banner: &Option<Vec<u8>>, code: &str| {
            banner.is_none().then(|| self.covers.get(code)).flatten()
        };
        let mut tiles: Vec<Tile> = self
            .home
            .view
            .titles
            .iter()
            .filter(|title| !menus.contains(&title.key))
            .map(|title| {
                let group = title.key.strip_prefix("game:").unwrap_or_default();
                let identity = entries
                    .iter()
                    .find(|entry| library::group_key(&entry.identity) == group)
                    .map(|entry| library::identity_key(&entry.identity));
                let stage = entries
                    .iter()
                    .filter(|entry| library::group_key(&entry.identity) == group)
                    .find_map(|entry| self.home.stage(&entry.source));
                Tile {
                    key: title.key.clone(),
                    name: title.name.clone(),
                    detail: format!("{} · {}", title.platform, title.code),
                    banner: title.banner.clone(),
                    picture: picture(&title.banner, &title.code),
                    last_played: title.last_played,
                    play_seconds: identity
                        .and_then(|key| times.get(&key).copied())
                        .unwrap_or(0),
                    unavailable: None,
                    // Rebuilding: the spinner until the new build is in.
                    needs_build: stage.is_some(),
                    status: stage
                        .as_ref()
                        .map(|stage| stage.0.clone())
                        .unwrap_or_default(),
                    progress: stage.and_then(|stage| stage.1),
                    kept_place: entries
                        .iter()
                        .find(|entry| library::group_key(&entry.identity) == group)
                        .is_some_and(|entry| {
                            alchemii_runtime::desktop::has_kept_place(
                                &self.home.root,
                                &state_identity(&entry.identity),
                            )
                        }),
                }
            })
            .collect();
        // Games still building in the background (or whose build failed): a spinner tile.
        let mut shown = BTreeSet::new();
        tiles.extend(
            self.scanned
                .iter()
                .filter(|disc| {
                    disc.source != menu_record
                        && !ready.contains(&disc.group)
                        && (self.home.pending(&disc.source)
                            || self.home.failed.contains_key(&disc.source))
                        && shown.insert(disc.group.clone())
                })
                .map(|disc| {
                    let stage = self.home.stage(&disc.source).unwrap_or_default();
                    Tile {
                        key: format!("build:{}", disc.source.display()),
                        name: disc.name.clone(),
                        detail: disc.detail.clone(),
                        banner: disc.banner.clone(),
                        picture: picture(&disc.banner, &disc.code),
                        last_played: None,
                        play_seconds: times.get(&disc.identity).copied().unwrap_or(0),
                        unavailable: self.home.failed.get(&disc.source).cloned(),
                        needs_build: true,
                        status: stage.0,
                        progress: stage.1,
                        kept_place: false,
                    }
                }),
        );
        // Recently played first, then by name.
        tiles.sort_by(|a, b| {
            b.last_played
                .cmp(&a.last_played)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        self.home.view.changed = false;
        tiles
    }

    fn play(&mut self, key: &str) -> std::result::Result<(), String> {
        if let Some(source) = key.strip_prefix("build:") {
            let source = PathBuf::from(source);
            if self.home.pending(&source) {
                return Err("Still building; it starts once the build is done.".into());
            }
            // Retry a failed build.
            self.home.build_in_background(source, false);
            return Ok(());
        }
        use alchemii_gui_rune::menu::{EARLIER, FRESH, RECORD};
        let (from, key) = if let Some(key) = key.strip_prefix(FRESH) {
            (crate::home::From::PowerOn, key)
        } else if let Some(key) = key.strip_prefix(EARLIER) {
            (crate::home::From::KeptPlace, key)
        } else if let Some(key) = key.strip_prefix(RECORD) {
            (crate::home::From::Record, key)
        } else {
            (crate::home::From::LastPlace, key)
        };
        let group = key.strip_prefix("game:").unwrap_or(key);
        self.home
            .play_game(group, from)
            .map_err(|error| error.to_string())
    }

    fn records(&self) -> bool {
        cfg!(feature = "dev-record")
    }

    fn check_record(&mut self, key: &str) -> std::result::Result<(), String> {
        let group = key.strip_prefix("game:").unwrap_or(key);
        let entry = self.home.newest(group).map_err(|error| error.to_string())?;
        crate::home::recordable(&entry)
    }

    fn title(&mut self, key: &str) -> Option<std::sync::mpsc::Receiver<title::Title>> {
        let source = if let Some(source) = key.strip_prefix("build:") {
            PathBuf::from(source)
        } else {
            let group = key.strip_prefix("game:").unwrap_or(key);
            library::read(&self.home.root)
                .ok()?
                .into_iter()
                .find(|entry| {
                    library::group_key(&entry.identity) == group && entry.source.exists()
                })?
                .source
        };
        crate::covers::title(source)
    }

    fn add(&mut self, files: Vec<PathBuf>) -> std::result::Result<(), String> {
        for file in files {
            if !usable(&file) {
                return Err(format!(
                    "{} is not a game file this build reads",
                    file.display()
                ));
            }
            let file = file.canonicalize().map_err(|error| error.to_string())?;
            self.prefs.hidden.retain(|path| *path != file);
            if !self.prefs.files.contains(&file) {
                self.prefs.files.push(file);
            }
        }
        self.save_prefs()?;
        self.start_scan();
        Ok(())
    }

    fn remove(&mut self, key: &str) -> std::result::Result<(), String> {
        let sources: Vec<PathBuf> = if let Some(source) = key.strip_prefix("build:") {
            let source = PathBuf::from(source);
            self.home.cancel(&source);
            vec![source]
        } else {
            let group = key.strip_prefix("game:").unwrap_or(key);
            let entries = library::read(&self.home.root).map_err(|error| error.to_string())?;
            let group_entries = || {
                entries
                    .iter()
                    .filter(|entry| library::group_key(&entry.identity) == group)
            };
            if group_entries().any(|entry| self.home.building_now(&entry.source)) {
                return Err("Wait for its build to finish.".into());
            }
            // Its managed builds under `<root>/games` go too; nothing outside that folder.
            let games = self.home.root.join("games");
            let folders: BTreeSet<PathBuf> = group_entries()
                .filter_map(|entry| {
                    let relative = entry.executable.strip_prefix(&games).ok()?;
                    Some(games.join(relative.components().next()?))
                })
                .collect();
            for folder in folders {
                if let Err(error) = fs::remove_dir_all(&folder) {
                    eprintln!("remove {}: {error}", folder.display());
                }
            }
            let sources = entries
                .iter()
                .filter(|entry| library::group_key(&entry.identity) == group)
                .map(|entry| entry.source.clone())
                .chain(
                    self.scanned
                        .iter()
                        .filter(|disc| disc.group == group)
                        .map(|disc| disc.source.clone()),
                )
                .collect();
            library::remove_group(&self.home.root, group).map_err(|error| error.to_string())?;
            self.home
                .show_library()
                .map_err(|error| error.to_string())?;
            sources
        };
        for source in sources {
            self.forget(source);
        }
        self.save_prefs()?;
        self.start_scan();
        Ok(())
    }

    fn rebuild(&mut self, key: &str) -> std::result::Result<(), String> {
        let group = key.strip_prefix("game:").unwrap_or(key);
        let entry = library::read(&self.home.root)
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|entry| library::group_key(&entry.identity) == group && entry.source.exists())
            .max_by_key(|entry| entry.built)
            .ok_or("Its disc is missing, so it can't be rebuilt.")?;
        self.home.build_in_background(entry.source, true);
        Ok(())
    }

    fn rebuilds(&self) -> bool {
        true
    }

    fn fresh_starts(&self) -> bool {
        true
    }

    fn extensions(&self) -> &'static [&'static str] {
        &EXTENSIONS
    }

    fn native_handoff(&self) -> bool {
        true
    }

    /// Only on Linux does the menu make a new window after every game.
    fn restart(&mut self, reason: &str) -> bool {
        if cfg!(target_os = "linux") {
            eprintln!("no window for the home menu, starting it afresh: {reason}");
            self.restart.set(true);
        }
        self.restart.get()
    }

    fn window_frame(&mut self, frame: Option<WindowFrame>) {
        self.home.view.frame = frame;
    }

    fn notice(&mut self) -> Option<Notice> {
        self.home.view.notice.take()
    }

    fn close(&mut self) -> bool {
        self.home.close()
    }

    fn over(&self) -> bool {
        self.home.quit
    }

    fn offers_wii_menu(&self) -> bool {
        true
    }

    fn wii_menu(&mut self) -> WiiMenu {
        if let Some(key) = &self.wii_menu_key {
            // Were its build gone later, it would only need that.
            self.wii_menu = WiiMenu::Unknown;
            return WiiMenu::Ready { key: key.clone() };
        }
        self.follow_wii_menu();
        self.wii_menu.clone()
    }

    fn find_wii_menu(&mut self, place: Option<PathBuf>) {
        match place {
            Some(place) => self.search(place),
            None => {
                self.wii_menu = WiiMenu::Unknown;
                self.adding = Adding::Nothing;
            }
        }
    }

    fn install_wii_menu(&mut self) -> std::result::Result<(), String> {
        let source = alchemii_disc::installed::title_record(&self.home.root, HOME_TITLE);
        if !matches!(self.adding, Adding::Found(_)) && source.is_file() {
            // It is installed and only needs its build.
            self.home.build_in_background(source, false);
            return Ok(());
        }
        self.at_rest()?;
        let Adding::Found(found) = std::mem::take(&mut self.adding) else {
            return Err("Choose where the Wii Menu is again.".into());
        };
        let (send, done) = mpsc::channel();
        let progress = Arc::new(AtomicU32::new(0));
        let (root, far) = (self.home.root.clone(), progress.clone());
        std::thread::spawn(move || {
            let result = wii_menu::install(&root, &found.disc, |done| {
                far.store((done * 100.) as u32, Ordering::Relaxed);
            });
            let _ = send.send(result);
        });
        self.adding = Adding::Install { done, progress };
        Ok(())
    }

    fn getting_ready(&self) -> Option<menu::GettingReady> {
        self.home.getting_ready()
    }

    fn stop_waiting(&mut self) -> std::result::Result<(), String> {
        self.home
            .stop_waiting(None)
            .map_err(|error| error.to_string())
    }

    fn choose_main_screen(&mut self, main: MainScreen) -> std::result::Result<(), String> {
        self.home.main = main;
        self.prefs.main_screen = main;
        self.save_prefs()
    }

    fn start_first(&mut self) -> Option<String> {
        (self.prefs.main_screen == MainScreen::WiiMenu)
            .then(|| self.wii_menu_key())
            .flatten()
    }

    fn menu_presented(&mut self) {
        if let Some(handoff) = &self.home.view.handoff
            && let Err(error) = handoff.present_menu()
        {
            self.home.view.messages.push(error.to_string());
        }
    }

    fn poll(&mut self) -> Poll {
        let game_window = match &self.home.view.handoff {
            _ if !self.home.running() => GameWindow::Idle,
            Some(handoff) => match handoff.returning() {
                Some(frame) if handoff.switching() || self.home.back_to_wii_menu() => {
                    GameWindow::Switching(frame)
                }
                // Closing the Wii Menu closes the app: its home menu has no part in that.
                Some(_) if self.home.in_wii_menu() && handoff.main_chosen().is_none() => {
                    GameWindow::Presented
                }
                Some(frame) => GameWindow::Returning(frame),
                None if handoff.game_presented() => GameWindow::Presented,
                None if handoff.starved() => GameWindow::Starving,
                None => GameWindow::Booting,
            },
            None => GameWindow::Booting,
        };
        let over = matches!(game_window, GameWindow::Returning(_));
        if over && !std::mem::replace(&mut self.over, over) {
            self.home.settings_back();
            // In its new order before anyone sees it.
            if let Err(error) = self.home.show_library() {
                self.home.view.messages.push(error.to_string());
            }
        }
        self.over = over;
        if self.home.running() && !over && self.dsu.is_some() {
            // The game has the phones now. The next menu reads the settings it leaves behind.
            self.dsu = None;
            self.phones = Default::default();
        }
        if let Err(error) = self.home.progress() {
            self.home.view.messages.push(error.to_string());
        }
        // Leaving the Wii Menu for Alchemii's own is remembered as well, and so is its disc.
        if self.prefs.main_screen != self.home.main || self.prefs.drive != self.home.drive {
            self.prefs.main_screen = self.home.main;
            self.prefs.drive = self.home.drive.clone();
            if let Err(error) = self.save_prefs() {
                self.home.view.messages.push(error);
            }
        }
        if std::mem::take(&mut self.home.view.retired) {
            self.start_scan();
        }
        let mut scanned = false;
        if let Some(receive) = &self.scan
            && let Ok((found, errors)) = receive.try_recv()
        {
            self.scanned = found;
            self.home.view.messages.extend(errors);
            self.scan = None;
            self.schedule();
            scanned = true;
        }
        let busy = if self.scan.is_some() {
            Some("Looking for games…".to_owned())
        } else {
            None
        };
        let game_window = match game_window {
            _ if self.home.quit => GameWindow::Presented,
            // It ended just now.
            _ if !self.home.running() => GameWindow::Idle,
            GameWindow::Idle => GameWindow::Booting,
            window => window,
        };
        Poll {
            game_window,
            changed: self.covers.poll() || self.home.view.changed || scanned,
            running: self.home.running(),
            // A game has its own window here, and `running` covers it.
            playing: false,
            busy,
            messages: std::mem::take(&mut self.home.view.messages),
        }
    }

    fn folders(&self) -> Vec<String> {
        self.prefs
            .folders
            .iter()
            .map(|folder| folder.display().to_string())
            .collect()
    }

    fn add_folder(&mut self, folder: PathBuf) -> std::result::Result<(), String> {
        self.prefs
            .add_folder(&folder)
            .map_err(|error| error.to_string())?;
        self.save_prefs()?;
        self.start_scan();
        Ok(())
    }

    fn remove_folder(&mut self, index: usize) -> std::result::Result<(), String> {
        self.prefs.remove_folder(index);
        self.save_prefs()?;
        // Games still waiting for their first build go with it.
        let ready = self.ready();
        for disc in &self.scanned {
            if !ready.contains(&disc.group) && !self.prefs.finds(&disc.source) {
                self.home.cancel(&disc.source);
            }
        }
        self.start_scan();
        Ok(())
    }

    fn settings(&mut self) -> std::result::Result<settings::Data, String> {
        let display = self
            .home
            .display_preferences()
            .map_err(|error| error.to_string())?;
        let capabilities = match &self.capabilities {
            Some(capabilities) => capabilities.clone(),
            None => {
                let probed = alchemii_runtime::desktop::display_capabilities()?;
                self.capabilities = Some(probed.clone());
                probed
            }
        };
        let config = self.home.settings().map_err(|error| error.to_string())?;
        let disc = settings::Disc::read(&config);
        let sound = settings::Sound::read(&config);
        let mut packs: Vec<String> = fs::read_dir(self.home.root.join("texture-packs"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        packs.sort();
        let overlay = alchemii_runtime::desktop::user_setting(overlay::SETTING)?;
        let dsu = dsu::load_preferences(self.home.explicit_config())?;
        let mut problems: Vec<String> = dsu
            .diagnostics
            .iter()
            .map(|row| match row.slot {
                Some(slot) => format!(
                    "Server {} slot {}: {}",
                    row.server + 1,
                    slot + 1,
                    row.message
                ),
                None => format!("Server {}: {}", row.server + 1, row.message),
            })
            .collect();
        if !dsu.conflicts.is_empty() {
            problems.push(
                dsu::ApplyError {
                    diagnostics: Vec::new(),
                    conflicts: dsu.conflicts.clone(),
                }
                .to_string(),
            );
        }
        Ok(settings::Data {
            display,
            capabilities,
            packs,
            sound,
            overlay: overlay::Overlay::from_value(overlay.as_ref()),
            dsu: controllers::DsuData {
                servers: dsu.servers,
                problems,
                overridden: dsu.overridden_by_config,
            },
            disc,
            offered: settings::Offered::DESKTOP,
        })
    }

    fn save_display(
        &mut self,
        edits: &alchemii_gui::display::Edits,
    ) -> std::result::Result<(), String> {
        alchemii_runtime::desktop::save_display_preferences(None, edits)
    }

    fn save_sound(&mut self, sound: settings::Sound) -> std::result::Result<(), String> {
        self.home
            .edit_settings(|config| sound.write(config, [false; 2]))
            .map_err(|error| error.to_string())
    }

    fn save_dsu(&mut self, servers: &[dsu::DsuServerConfig]) -> std::result::Result<(), String> {
        match &mut self.dsu {
            Some(manager) => manager.apply(servers.to_vec()),
            None => dsu::save_preferences(servers),
        }
        .map_err(|error| error.to_string())
    }

    fn dsu_status(&mut self) -> Vec<dsu::DsuServerStatus> {
        self.load_dsu();
        let Some(manager) = &mut self.dsu else {
            return Vec::new();
        };
        manager.tick();
        manager.status()
    }

    fn dsu_servers(&mut self) -> Option<Vec<dsu::DsuServerConfig>> {
        let manager = self.dsu.as_ref()?;
        Some(manager.preferences().servers.clone())
    }

    fn level_phone(&mut self, server: usize, slot: usize) -> std::result::Result<String, String> {
        let manager = self.dsu.as_mut().ok_or("The phone is not connected.")?;
        manager
            .calibrate_motion(server, slot)
            .map(|_| alchemii_dsu::LEVEL_SAVED.to_owned())
    }

    fn save_disc(&mut self, disc: settings::Disc) -> std::result::Result<(), String> {
        self.home
            .edit_settings(|config| disc.write(config, false))
            .map_err(|error| error.to_string())
    }

    fn phone_point(&mut self) -> Option<Option<[f32; 2]>> {
        self.phone_point.take()
    }

    fn pads(&mut self) -> Option<Vec<alchemii_runtime::desktop::host::Navigate>> {
        let pads = self.pads.get_or_insert_with(|| {
            alchemii_runtime::desktop::host::MenuPads::open()
                .map_err(|error| eprintln!("game controllers unavailable: {error}"))
                .ok()
        });
        let steps = pads.as_mut().map(|pads| pads.poll());
        let learning = pads.as_ref().is_some_and(|pads| pads.is_learning());
        let phones = self.phone_steps();
        let live = self.dsu.as_ref().is_some_and(|dsu| dsu.any_live());
        if learning || !live {
            return steps;
        }
        Some(steps.into_iter().flatten().chain(phones).collect())
    }

    fn pad_count(&self) -> Option<usize> {
        let pads = self.pads.as_ref()?.as_ref()?;
        Some(pads.devices().iter().flatten().count())
    }

    fn controls(&mut self) -> std::result::Result<alchemii_gui::controls::Controls, String> {
        let config = self.home.settings().map_err(|error| error.to_string())?;
        Ok(alchemii_gui::controls::Controls::read(&config))
    }

    fn save_controls(
        &mut self,
        controls: &alchemii_gui::controls::Controls,
    ) -> std::result::Result<(), String> {
        self.home
            .edit_settings(|config| controls.write(config))
            .map_err(|error| error.to_string())
    }

    fn sources(&mut self) -> alchemii_gui_rune::ports::Sources {
        let pads = self.pads.get_or_insert_with(|| {
            alchemii_runtime::desktop::host::MenuPads::open()
                .map_err(|error| eprintln!("game controllers unavailable: {error}"))
                .ok()
        });
        let gamepads = pads
            .as_ref()
            .map(alchemii_runtime::desktop::host::MenuPads::devices)
            .unwrap_or_default();
        alchemii_gui_rune::ports::Sources {
            gamepads,
            keyboard: true,
            real_remotes: [false; 4],
            real_remote_support: true,
            extensions: [None; 4],
            motion_plus_override: [false; 4],
            phones: None,
        }
    }

    fn save_overlay(&mut self, overlay: &overlay::Overlay) -> std::result::Result<(), String> {
        alchemii_runtime::desktop::save_user_setting(overlay::SETTING, overlay.to_value())
    }
}

pub(crate) fn run(
    root: &Path,
    config: Option<&Path>,
    message: Option<&str>,
    real_remotes: bool,
) -> Result<()> {
    // Before the controller library, which would take the signals.
    ending::install();
    ending::claim();
    let mut home = Home::new(root, config, real_remotes, RuneView::default())?;
    home.show_library()?;
    for message in message.into_iter().chain(crate::DEBUG_WARNING) {
        home.message(message)?;
    }
    let mut runner = RuneMenu::new(home, root);
    runner.start_scan();
    let restart = runner.restart.clone();
    let ended = menu::run(Box::new(runner));
    #[cfg(target_os = "linux")]
    if restart.get() && !ending::requested() {
        return Err(start_afresh().into());
    }
    let _ = restart;
    ended?;
    Ok(())
}

/// Puts a new process of the app in this one's place, with the same arguments and storage. The
/// menu is gone by now, and has waited for what the last game had to write. Returns the reason if
/// that is not possible.
#[cfg(target_os = "linux")]
fn start_afresh() -> String {
    use std::os::unix::process::CommandExt;
    let error = std::env::current_exe().map_or_else(
        |error| error,
        |app| {
            std::process::Command::new(app)
                .args(std::env::args_os().skip(1))
                // They start games by themselves, or fail this menu again.
                .env_remove("ALCHEMII_HOME_START")
                .env_remove("ALCHEMII_HOME_NEXT")
                .env_remove("ALCHEMII_HOME_AGAIN")
                .env_remove("ALCHEMII_RUNE_REFUSE_WINDOW")
                .exec()
        },
    );
    format!("the home menu could not start afresh: {error}")
}

#[cfg(test)]
mod tests {
    use super::Prefs;

    /// A menu whose last game is over and still writes for `seconds`, and the file it writes.
    #[cfg(unix)]
    fn still_writing(name: &str, seconds: &str) -> (super::RuneMenu, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("alchemii-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut home = super::Home::new(&root, None, false, super::RuneView::default()).unwrap();
        // What the game's window and the menu tell each other.
        let handoff = home.session.window_handoff();
        std::fs::write(home.session.directory().join("return-to-menu"), "null").unwrap();
        home.view.handoff = Some(handoff);
        let written = root.join("written");
        let child = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep $1; echo all > \"$2\"", "sh", seconds])
            .arg(&written)
            .spawn()
            .unwrap();
        home.runs(child);
        (super::RuneMenu::new(home, &root), written)
    }

    #[cfg(unix)]
    #[test]
    fn saves_cannot_change_and_no_game_starts_while_the_last_one_writes() {
        use alchemii_gui_rune::menu::{GameWindow, Menu as _};
        use alchemii_runtime::desktop::save_data;
        let (mut menu, written) = still_writing("writing", "1");
        let root = menu.home.root.clone();
        assert!(matches!(menu.poll().game_window, GameWindow::Returning(_)));
        let id = serde_json::to_string(&save_data::Id::Miis).unwrap();
        let file = root.join("backup");
        for refused in [
            menu.delete_save(&id),
            menu.restore_save(&id, &file),
            menu.backup_save(&id, &file),
            menu.undo_save(),
            menu.storage_file(true, &file),
            menu.storage_file(false, &file),
        ] {
            let error = refused.unwrap_err();
            assert!(error.contains("still saving"), "{error}");
        }
        assert!(!file.exists());
        // The game's own tile too: nothing starts beside the one that writes.
        let _ = menu.play("game:test");
        assert!(menu.home.running() && !written.exists());

        menu.home.wait().unwrap();
        assert!(written.exists());
        assert!(menu.at_rest().is_ok());
        drop(menu);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn quitting_the_menu_waits_for_the_last_game_to_write() {
        let (menu, written) = still_writing("quitting", "0.5");
        let root = menu.home.root.clone();
        drop(menu);
        assert_eq!(std::fs::read_to_string(&written).unwrap(), "all\n");
        // Its play time counts as well.
        assert!(crate::library::play_times(&root).unwrap()["test"] >= 60);
        std::fs::remove_dir_all(&root).unwrap();
    }

    const GAME: u64 = 0x0001_0000_5445_5354;

    /// A library whose Wii Menu and game are made up: each runs a script that does as `wii` and
    /// `game` say. The scripts note their starts in `<root>/runs`.
    #[cfg(unix)]
    fn made_up(name: &str, wii: &str, game: &str) -> (super::RuneMenu, std::path::PathBuf) {
        use alchemii_gui_rune::{main_screen::MainScreen, menu::Menu as _};
        use alchemii_runtime::desktop::HOME_TITLE;
        use std::os::unix::fs::PermissionsExt as _;
        let root = std::env::temp_dir().join(format!("alchemii-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let entry = |title: u64, code: &str, does: &str| {
            let executable = root.join(code);
            let script = format!(
                "#!/bin/sh\nroot='{}'\n\
                 echo \"{code} ${{ALCHEMII_MAIN_SCREEN-none}}${{ALCHEMII_DISC_IN_DRIVE:+ disc}}${{ALCHEMII_NOTICE:+ told}}\" >> \"$root/runs\"\n\
                 echo \"$@\" > \"$root/options-{code}\"\n\
                 echo \"$ALCHEMII_NOTICE\" > \"$root/notice\"\n\
                 while [ \"$1\" != --handover ]; do shift; done\n\
                 start() {{ echo \"{{\\\"title\\\":$1,\\\"reason\\\":\\\"launch\\\"}}\" > \"$out\"; exit 42; }}\n\
                 out=\"$2\"\nshown() {{ : > \"${{out%/*}}/game-presented\"; }}\n\
                 insert() {{ echo $1 > \"${{out%/*}}/disc\"; }}\n\
                 alchemii() {{ echo '\"alchemii\"' > \"${{out%/*}}/main-screen\"; }}\n\
                 runs=$(grep -c {code} \"$root/runs\")\n{does}\n",
                root.display()
            );
            std::fs::write(&executable, script).unwrap();
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
            let meta = executable.metadata().unwrap();
            serde_json::json!({
                "code": code,
                "identity": alchemii_disc::Identity {
                    identifier: code.into(),
                    disc_number: 0,
                    revision: 0,
                    console: alchemii_disc::Console::Wii,
                },
                "title": title,
                "platform": "Channel",
                "source": executable,
                "executable": executable,
                "target": crate::launcher::host().unwrap(),
                "built": meta.modified().unwrap(),
                "window": true,
                "play_v2": true,
                "open_settings": true,
                "artifact_modified": meta.modified().unwrap(),
                "artifact_size": meta.len(),
            })
        };
        let library = [entry(HOME_TITLE, "MENU", wii), entry(GAME, "TEST", game)];
        std::fs::write(
            root.join("library.json"),
            serde_json::to_vec(&library).unwrap(),
        )
        .unwrap();
        let mut home = super::Home::new(&root, None, false, super::RuneView::default()).unwrap();
        home.show_library().unwrap();
        let mut menu = super::RuneMenu::new(home, &root);
        menu.choose_main_screen(MainScreen::WiiMenu).unwrap();
        (menu, root)
    }

    /// Starts the Wii Menu and polls until nothing runs any more. What was started, in order.
    #[cfg(unix)]
    fn follow(menu: &mut super::RuneMenu) -> Vec<String> {
        use alchemii_gui_rune::menu::Menu as _;
        let key = menu.start_first().unwrap();
        menu.play(&key).unwrap();
        let since = std::time::Instant::now();
        while menu.home.running() {
            assert!(since.elapsed().as_secs() < 30);
            menu.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::fs::read_to_string(menu.home.root.join("runs"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn a_game_the_wii_menu_starts_goes_back_to_it_and_closing_it_ends_the_app() {
        use alchemii_gui_rune::{main_screen::MainScreen, menu::Menu as _};
        let wii = format!("shown; [ $runs = 1 ] && start {GAME}");
        let (mut menu, root) = made_up("wii-loop", &format!("{wii}\nexit 0"), "shown; exit 0");
        // A main screen is not a game.
        let tiles: Vec<_> = menu.tiles().into_iter().map(|tile| tile.key).collect();
        assert_eq!(tiles, ["game:TEST:0"]);
        assert_eq!(
            follow(&mut menu),
            ["MENU here", "TEST title-home-wii", "MENU here"]
        );
        assert!(menu.over());
        assert_eq!(Prefs::read(&root).main_screen, MainScreen::WiiMenu);
        // Both play as any play build does.
        for code in ["MENU", "TEST"] {
            let options = std::fs::read_to_string(root.join(format!("options-{code}"))).unwrap();
            assert!(options.split_whitespace().any(|option| option == "--play"));
        }
        drop(menu);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A GameCube disc has no title in the library: the Wii Menu starts what is in its drive.
    #[cfg(unix)]
    #[test]
    fn the_wii_menu_starts_the_disc_in_its_drive_and_switches_off() {
        use alchemii_gui_rune::{main_screen::MainScreen, menu::Menu as _};
        let home = alchemii_runtime::desktop::HOME_TITLE;
        let wii = format!(
            "shown\ncase $runs in 1) start {GAME};; 2) start 0;; 3) insert 1; start {home};; esac"
        );
        let (mut menu, root) = made_up("wii-disc", &wii, "shown; exit 0");
        let library = root.join("library.json");
        let mut entries: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&library).unwrap()).unwrap();
        entries[1]["title"] = serde_json::Value::Null;
        entries[1]["platform"] = "GameCube".into();
        std::fs::write(&library, serde_json::to_vec(&entries).unwrap()).unwrap();
        assert_eq!(
            follow(&mut menu),
            ["MENU here disc", "TEST title-home-wii", "MENU here disc"]
        );
        // The console was switched off: Alchemii's own home menu, for this time.
        menu.poll();
        assert!(!menu.over());
        assert_eq!(Prefs::read(&root).main_screen, MainScreen::WiiMenu);
        // The second choice is no disc, and it is remembered.
        assert_eq!(follow(&mut menu)[3..], ["MENU here disc", "MENU here"]);
        menu.poll();
        assert_eq!(Prefs::read(&root).drive, crate::drive::Choice::Empty);
        drop(menu);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn choosing_alchemii_in_the_wii_menu_is_remembered() {
        use alchemii_gui_rune::{main_screen::MainScreen, menu::Menu as _};
        let home = alchemii_runtime::desktop::HOME_TITLE;
        let (mut menu, root) = made_up("wii-left", &format!("shown; alchemii; start {home}"), "");
        assert_eq!(follow(&mut menu), ["MENU here"]);
        menu.poll();
        assert!(!menu.over());
        assert_eq!(Prefs::read(&root).main_screen, MainScreen::Alchemii);
        assert_eq!(menu.start_first(), None);
        drop(menu);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// It would keep the app from opening.
    #[cfg(unix)]
    #[test]
    fn a_wii_menu_that_fails_gives_way_to_alchemiis_own_and_says_why() {
        use alchemii_gui_rune::menu::Menu as _;
        let (mut menu, root) = made_up("wii-fails", "exit 1", "");
        // It gets one more try, without a word.
        assert_eq!(follow(&mut menu), ["MENU here", "MENU here"]);
        menu.poll();
        assert!(!menu.over() && menu.notice().is_some());
        assert_eq!(menu.start_first(), None);
        drop(menu);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Spec 03h section 5.6: the message is over the Wii Menu, not on Alchemii's home menu.
    #[cfg(unix)]
    #[test]
    fn the_wii_menu_says_why_a_title_did_not_go_on() {
        use alchemii_gui_rune::{main_screen::MainScreen, menu::Menu as _};
        let missing = GAME + 1;
        let wii =
            format!("shown; case $runs in 1) start {GAME};; 2) start {missing};; esac; exit 0");
        let (mut menu, root) = made_up("wii-tells", &wii, "shown; exit 1");
        assert_eq!(
            follow(&mut menu),
            [
                "MENU here",
                "TEST title-home-wii",
                "MENU here told",
                "MENU here told"
            ]
        );
        assert!(menu.over() && menu.notice().is_none());
        assert_eq!(Prefs::read(&root).main_screen, MainScreen::WiiMenu);
        drop(menu);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// [`made_up`], but the game is a channel that is installed and has no build yet. `builds`
    /// is what a build does, after which the library has it.
    #[cfg(unix)]
    fn not_built(name: &str, wii: &str, builds: &str) -> (super::RuneMenu, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt as _;
        let (mut menu, root) = made_up(name, wii, "shown; exit 0");
        let record = crate::library::tests::install(&root, GAME, 1, b"data");
        let library = root.join("library.json");
        let mut entries: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&library).unwrap()).unwrap();
        entries[1]["source"] = record.canonicalize().unwrap().to_str().unwrap().into();
        std::fs::write(root.join("built"), serde_json::to_vec(&entries).unwrap()).unwrap();
        entries.as_array_mut().unwrap().pop();
        std::fs::write(&library, serde_json::to_vec(&entries).unwrap()).unwrap();
        menu.home.builder = root.join("builder");
        let script = format!(
            "#!/bin/sh\nroot='{}'\necho build >> \"$root/builds\"\n{builds}\n\
             cp \"$root/built\" \"$root/library.json\"\n",
            root.display()
        );
        std::fs::write(&menu.home.builder, script).unwrap();
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&menu.home.builder, mode).unwrap();
        (menu, root)
    }

    /// Polls until `done`.
    #[cfg(unix)]
    fn until(menu: &mut super::RuneMenu, done: impl Fn(&super::RuneMenu) -> bool) {
        use alchemii_gui_rune::menu::Menu as _;
        let since = std::time::Instant::now();
        while !done(menu) {
            assert!(since.elapsed().as_secs() < 30);
            menu.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[cfg(unix)]
    fn lines(root: &std::path::Path, file: &str) -> Vec<String> {
        let text = std::fs::read_to_string(root.join(file)).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    /// Spec 03h section 5.5.
    #[cfg(unix)]
    #[test]
    fn a_channel_without_a_build_is_waited_for_and_then_starts() {
        use alchemii_gui_rune::menu::Menu as _;
        let wii = format!("shown; [ $runs = 1 ] && start {GAME}; exit 0");
        let hold = "while [ ! -e \"$root/go\" ]; do sleep 0.01; done";
        let (mut menu, root) = not_built("wii-builds", &wii, hold);
        assert_eq!(follow(&mut menu), ["MENU here"]);
        let waiting = menu.getting_ready().unwrap();
        assert_eq!(waiting.name, "the channel");
        assert!(menu.notice().is_none() && !menu.over());
        std::fs::write(root.join("go"), "").unwrap();
        until(&mut menu, |menu| menu.over());
        assert!(menu.getting_ready().is_none());
        assert_eq!(
            lines(&root, "runs"),
            ["MENU here", "TEST title-home-wii", "MENU here"]
        );
        assert_eq!(lines(&root, "builds").len(), 1);
        drop(menu);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_build_that_cannot_start_ends_the_wait_and_says_why() {
        use alchemii_gui_rune::menu::Menu as _;
        let wii = format!("shown; [ $runs = 1 ] && start {GAME}; exit 0");
        let (mut menu, root) = not_built("wii-no-builder", &wii, "");
        std::fs::remove_file(&menu.home.builder).unwrap();
        assert_eq!(follow(&mut menu), ["MENU here", "MENU here told"]);
        assert!(menu.over() && menu.getting_ready().is_none());
        assert!(lines(&root, "notice")[0].contains("could not be made ready"));
        drop(menu);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The build goes on under the Wii Menu, never starts anything there, and is not made twice.
    #[cfg(unix)]
    #[test]
    fn who_goes_back_to_the_wii_menu_finds_the_build_done() {
        use alchemii_gui_rune::menu::Menu as _;
        let wii = format!(
            "shown; case $runs in 1) start {GAME};; \
             2) while [ ! -e \"$root/seen\" ]; do sleep 0.01; done; \
             start {GAME};; esac; exit 0"
        );
        let hold = "while [ ! -e \"$root/go\" ]; do sleep 0.01; done";
        let (mut menu, root) = not_built("wii-back", &wii, hold);
        follow(&mut menu);
        assert!(menu.getting_ready().is_some());
        menu.stop_waiting().unwrap();
        assert!(menu.getting_ready().is_none() && menu.home.in_wii_menu());
        // Only now: the made-up build doesn't lock the library.
        std::fs::write(root.join("go"), "").unwrap();
        let record = alchemii_disc::installed::title_record(&root, GAME);
        let record = record.canonicalize().unwrap();
        until(&mut menu, |menu| !menu.home.pending(&record));
        assert!(menu.home.in_wii_menu());
        assert_eq!(lines(&root, "runs"), ["MENU here", "MENU here"]);
        std::fs::write(root.join("seen"), "").unwrap();
        until(&mut menu, |menu| menu.over());
        assert_eq!(
            lines(&root, "runs")[2..],
            ["TEST title-home-wii", "MENU here"]
        );
        assert_eq!(lines(&root, "builds").len(), 1);
        drop(menu);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Asked for again while its build still runs, it is waited for again.
    #[cfg(unix)]
    #[test]
    fn a_channel_whose_build_fails_leads_back_to_the_wii_menu_which_says_so() {
        use alchemii_gui_rune::menu::Menu as _;
        let wii = format!("shown; [ $runs -lt 3 ] && start {GAME}; exit 0");
        let hold = "while [ ! -e \"$root/go\" ]; do sleep 0.01; done; exit 1";
        let (mut menu, root) = not_built("wii-build-fails", &wii, hold);
        follow(&mut menu);
        menu.stop_waiting().unwrap();
        until(&mut menu, |menu| menu.getting_ready().is_some());
        std::fs::write(root.join("go"), "").unwrap();
        until(&mut menu, |menu| menu.over());
        assert_eq!(
            lines(&root, "runs"),
            ["MENU here", "MENU here", "MENU here told"]
        );
        assert_eq!(lines(&root, "builds").len(), 1);
        assert!(menu.notice().is_none());
        drop(menu);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The disc in the drive, whose file goes away while the Wii Menu runs.
    #[cfg(unix)]
    #[test]
    fn a_disc_whose_file_is_missing_leads_back_to_the_wii_menu_which_says_so() {
        use alchemii_gui_rune::menu::Menu as _;
        let wii = format!("shown; [ $runs = 1 ] && rm \"$root/game.iso\" && start {GAME}; exit 0");
        let (mut menu, root) = made_up("wii-no-disc", &wii, "shown; exit 0");
        let file = root.join("game.iso");
        std::fs::write(&file, "").unwrap();
        let library = root.join("library.json");
        let mut entries: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&library).unwrap()).unwrap();
        entries[1]["platform"] = "Wii".into();
        entries[1]["source"] = file.to_str().unwrap().into();
        std::fs::write(&library, serde_json::to_vec(&entries).unwrap()).unwrap();
        assert_eq!(follow(&mut menu), ["MENU here disc", "MENU here told"]);
        assert!(menu.over() && menu.getting_ready().is_none() && menu.notice().is_none());
        let told = lines(&root, "notice").concat();
        assert!(told.contains("not where it was"), "{told}");
        drop(menu);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_wii_menu_is_looked_for_only_in_the_place_the_player_chose() {
        use alchemii_gui_rune::{main_screen::WiiMenu, menu::Menu as _};
        let root = std::env::temp_dir().join(format!("alchemii-where-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (empty, discs) = (root.join("empty"), root.join("discs"));
        for folder in [&empty, &discs] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let disc = discs.join("a.iso");
        std::fs::write(&disc, "not a disc").unwrap();
        std::fs::write(discs.join("notes.txt"), "").unwrap();
        assert_eq!(super::files_in(&discs).len(), 1);
        let home = super::Home::new(&root, None, false, super::RuneView::default()).unwrap();
        let mut menu = super::RuneMenu::new(home, &root);
        let mut looked = |place: Option<&std::path::Path>| {
            menu.find_wii_menu(place.map(Into::into));
            loop {
                match menu.wii_menu() {
                    WiiMenu::Looking => std::thread::yield_now(),
                    state => return state,
                }
            }
        };
        assert_eq!(looked(None), WiiMenu::Unknown);
        assert_eq!(looked(Some(&empty)), WiiMenu::Missing);
        // What else is in a folder is no news; the one file that was chosen is.
        assert_eq!(looked(Some(&discs)), WiiMenu::Missing);
        std::fs::remove_file(&disc).unwrap();
        let failed = looked(Some(&disc));
        assert!(matches!(failed, WiiMenu::Failed { .. }), "{failed:?}");
        assert_eq!(looked(None), WiiMenu::Unknown);
        drop(menu);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_games_folder_is_kept_once_and_forgets_its_hidden_games_when_removed() {
        let root = std::env::temp_dir().join(format!("alchemii-folders-{}", std::process::id()));
        let (one, two) = (root.join("one"), root.join("two"));
        for folder in [&one, &two] {
            std::fs::create_dir_all(folder).unwrap();
        }
        super::add_folder(&root, &one).unwrap();
        super::add_folder(&root, &one).unwrap();
        super::add_folder(&root, &two).unwrap();
        assert!(super::add_folder(&root, &root.join("missing")).is_err());
        let mut prefs = Prefs::read(&root);
        assert_eq!(prefs.folders.len(), 2);
        let (gone, kept) = (
            prefs.folders[0].join("a.iso"),
            prefs.folders[1].join("b.iso"),
        );
        prefs.hidden = vec![gone.clone(), kept.clone()];
        prefs.remove_folder(0);
        assert_eq!(prefs.hidden, std::slice::from_ref(&kept));
        assert!(prefs.finds(&kept) && !prefs.finds(&gone));
        prefs.write(&root).unwrap();
        assert_eq!(Prefs::read(&root).folders.len(), 1);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
