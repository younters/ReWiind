//! Native home screen and its build queue (spec 07 section 3). The builds, launches and
//! handovers live here; a [`View`] draws them: the Rune menu (docs/rune-gui-rust.md).

use crate::{drive, hand_over, launcher, library, trouble};
use alchemii_gui::Title;
use alchemii_gui_rune::main_screen::{DISCS_ENV, MainScreen, NOTICE_ENV, PLACE_ENV, Place};
use alchemii_gui_rune::menu::{GettingReady, Notice};
use alchemii_runtime::desktop::{
    HOME_TITLE, Settings, default_card_path, title_save_bytes, write_host_file,
};
use alchemii_runtime::desktop::{ending, wii_menu};
use alchemii_runtime::game_library::Refused;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs,
    io::{Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Instant, UNIX_EPOCH},
};

pub(crate) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// What draws the home screen.
pub(crate) trait View {
    /// The library changed: `titles` are the host's builds.
    fn library(&mut self, titles: Vec<Title>, settings: &Value) -> Result<()>;
    fn message(&mut self, text: String);
    /// A game could not start or go on.
    fn notice(&mut self, notice: Notice);
    /// A build this app cannot play was taken out of use, and its game needs a new one.
    fn retired(&mut self);
    /// Whether the running game has drawn anything yet.
    fn shown(&self) -> bool;
    /// The main screen the player chose in the running title's window.
    /// The disc the player put in the Wii Menu's drive, of those it was told of.
    fn disc_chosen(&self) -> Option<usize> {
        None
    }
    fn main_chosen(&self) -> Option<MainScreen> {
        None
    }
    /// The running build's log tail.
    fn log(&mut self, log: String, running: bool, queued: usize);
    /// Shows the home window again when a title ends, or hides it while one runs.
    fn show(&mut self, visible: bool);
    /// The tiles need reloading (a build started, ended or was queued).
    fn changed(&mut self) {}
    /// Where a launched title should centre its window.
    fn center(&self) -> Option<[f64; 2]>;
    /// Gives a native shell the launcher's per-session path and a chance to attach placement.
    fn configure_launch(&mut self, _: &mut Command, _: &launcher::Session) -> Result<()> {
        Ok(())
    }
}

/// Where a game starts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum From {
    /// Its resume state, when there is one (spec 06e section 5).
    LastPlace,
    /// The newest of its kept places.
    KeptPlace,
    PowerOn,
    /// Power-on, recording the play (spec 06e section 9).
    Record,
}

/// Why `entry` can't be recorded: only this app's own runtime is sure to know how.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub(crate) fn recordable(entry: &library::Entry) -> std::result::Result<(), String> {
    if entry.interface.is_some() {
        return Ok(());
    }
    Err("This game's build is too old to record. Rebuild it, then record.".into())
}

/// Makes the folder of a new recording of `entry`.
fn recording_folder(root: &Path, entry: &library::Entry) -> Result<PathBuf> {
    let identity = &entry.identity;
    let game = alchemii_runtime::states::GameIdentity::new(
        &identity.identifier,
        identity.disc_number,
        identity.revision,
        &[0; 32],
    );
    let folder = root.join("recordings").join(game.directory());
    #[cfg(feature = "gui")]
    let name = alchemii_gui_rune::file_stamp();
    #[cfg(not(feature = "gui"))]
    let name = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_secs()
        .to_string();
    let folder = folder.join(name);
    fs::create_dir_all(&folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    Ok(folder)
}

pub(crate) struct Job {
    pub source: PathBuf,
    /// Skip the build cache (Rebuild).
    pub fresh: bool,
}

/// A title the player started that has to be built first (spec 03h section 5.5).
struct Waiting {
    /// Its build's `Job::source`.
    source: PathBuf,
    name: String,
}

/// How a title that another one asked for can go on.
enum Way {
    Plays(Box<library::Entry>),
    NeedsBuild(Waiting),
    /// Not at all, and why.
    Missing(Notice),
}

/// The title that is running.
struct Playing {
    /// `library::identity_key`
    identity: String,
    /// `library::Entry::key`
    build: String,
    /// It is the Wii Menu, not a game.
    wii_menu: bool,
    name: String,
    source: PathBuf,
    started: Instant,
}

struct Build {
    job: Job,
    process: Process,
    log: fs::File,
    /// `<out>/build.pid`, removed when the build ends.
    pid_file: PathBuf,
    /// What the building tile says, from the log and the shard progress file, read at 2 Hz.
    stage: (String, Option<f32>),
    stage_read: Option<Instant>,
}

/// A build's stage for its tile: the last `stage N:` line of the log says which stages are
/// done, and `build.progress` counts the shards while they are compiled: during stage 4 by our
/// own code generator, during stage 5 by clang.
fn build_stage(dir: &Path) -> (String, Option<f32>) {
    let log = fs::read_to_string(dir.join("build.log")).unwrap_or_default();
    let done = log
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("stage ")?;
            let (number, _) = rest.split_once(':')?;
            number.parse::<u8>().ok()
        })
        .max()
        .unwrap_or(0);
    let text = match done {
        0 => "Reading disc",
        1 | 2 => "Finding code",
        3 | 4 => {
            let shards = fs::read_to_string(dir.join("build.progress"))
                .ok()
                .and_then(|text| {
                    let (done, total) = text.trim().split_once(' ')?;
                    Some((done.parse::<u32>().ok()?, total.parse::<u32>().ok()?))
                })
                .filter(|(_, total)| *total > 0);
            return match shards {
                Some((done, total)) if done < total => {
                    let fraction = done as f32 / total as f32;
                    (
                        format!("Compiling {}%", (fraction * 100.) as u32),
                        Some(fraction),
                    )
                }
                Some(_) => ("Linking".to_owned(), Some(1.)),
                None if done == 3 => ("Translating".to_owned(), None),
                None => ("Compiling".to_owned(), None),
            };
        }
        _ => "Finishing",
    };
    (text.to_owned(), None)
}

/// A home build's process: started by this home menu, or adopted from an earlier one (they
/// outlive the menu).
enum Process {
    Own(Child),
    Adopted {
        pid: u32,
        since: std::time::SystemTime,
        checked: Instant,
    },
}

/// What `<out>/build.pid` records.
#[derive(serde::Deserialize, serde::Serialize)]
struct PidFile {
    pid: u32,
    source: PathBuf,
}

/// Whether `pid` is still a `alchemii build` of `source`.
fn build_alive(pid: u32, source: &Path) -> bool {
    #[cfg(unix)]
    {
        Command::new("ps")
            .args(["-ww", "-o", "command=", "-p", &pid.to_string()])
            .output()
            .is_ok_and(|output| {
                let command = String::from_utf8_lossy(&output.stdout);
                command.contains(" build ") && command.contains(&*source.to_string_lossy())
            })
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, source);
        false
    }
}

pub(crate) struct Home<V> {
    pub root: PathBuf,
    config: PathBuf,
    real_remotes: bool,
    pub host: String,
    pub view: V,
    settings: Value,
    explicit_config: bool,
    pub session: launcher::Session,
    child: Option<Child>,
    /// When the system asked this process to end: nothing new starts.
    closing: Option<Instant>,
    /// What games go back to.
    pub main: MainScreen,
    /// The disc the player wants in the Wii Menu's drive, and the one that is.
    pub drive: drive::Choice,
    inserted: Option<drive::Inserted>,
    /// The choices the running Wii Menu was told of.
    offered: Vec<drive::Choice>,
    /// The Wii Menu was closed as the main screen, so the app is too.
    pub quit: bool,
    /// The Wii Menu's last run failed.
    menu_failed: bool,
    /// What the Wii Menu says when it starts next.
    tell: Option<String>,
    /// The running title's identity and start, for its play time.
    playing: Option<Playing>,
    /// The settings an older build was given in place of the configuration file.
    strict: Option<Value>,
    pub queued: VecDeque<Job>,
    /// What builds: this app.
    pub builder: PathBuf,
    /// It starts as soon as its build is done. Nothing runs meanwhile.
    waiting: Option<Waiting>,
    /// The running builds: this menu's own (one at a time) and any adopted ones.
    builds: Vec<Build>,
    /// Background builds that failed, by source, with a short reason.
    pub failed: std::collections::BTreeMap<PathBuf, String>,
}

impl<V: View> Home<V> {
    pub fn new(root: &Path, config: Option<&Path>, real_remotes: bool, view: V) -> Result<Self> {
        launcher::remember(root, true)?;
        if let Err(error) = library::prune(root) {
            eprintln!("library: {error}");
        }
        let builds = adopt(root);
        Ok(Home {
            root: root.to_owned(),
            real_remotes,
            config: config.map_or_else(|| root.join("config.json"), Path::to_owned),
            host: launcher::host()?,
            view,
            settings: json!({}),
            explicit_config: config.is_some(),
            session: launcher::Session::new(root)?,
            child: None,
            closing: None,
            main: MainScreen::default(),
            drive: Default::default(),
            inserted: None,
            offered: Vec::new(),
            quit: false,
            menu_failed: false,
            tell: None,
            playing: None,
            strict: None,
            queued: VecDeque::new(),
            builder: std::env::current_exe()?,
            waiting: None,
            builds,
            failed: Default::default(),
        })
    }

    /// Asks the running game to end with its saves written, once. True when none runs any more,
    /// or when it does not react: it is left alone then, for it may still be writing.
    pub fn close(&mut self) -> bool {
        const PATIENCE: std::time::Duration = std::time::Duration::from_secs(20);
        let asked = self.closing.is_some();
        let since = *self.closing.get_or_insert_with(Instant::now);
        let Some(child) = &self.child else {
            return true;
        };
        if !asked {
            ending::ask_to_end(child.id());
        }
        since.elapsed() > PATIENCE
    }

    /// The game is over: what its own menu saved applies here, before anything changes it again.
    pub fn settings_back(&mut self) {
        if let Some(given) = self.strict.take()
            && let Err(error) = self.keep_strict_edits(&given)
        {
            eprintln!("settings: {error}");
        }
    }

    /// `child` as the game that runs.
    #[cfg(test)]
    pub fn runs(&mut self, child: Child) {
        self.child = Some(child);
        self.playing = Some(Playing {
            identity: "test".into(),
            build: String::new(),
            wii_menu: false,
            name: "Test Game".into(),
            source: PathBuf::new(),
            started: Instant::now() - std::time::Duration::from_secs(60),
        });
    }

    /// Waits for a game that is already over to write its saves away.
    pub fn wait(&mut self) -> Result<()> {
        if let Some(mut child) = self.child.take() {
            let status = child.wait()?;
            self.finish_title(status)?;
        }
        Ok(())
    }

    pub fn running(&self) -> bool {
        self.child.is_some()
    }

    /// The `--config` file, when one was given and exists.
    pub(crate) fn explicit_config(&self) -> Option<&Path> {
        self.config().filter(|_| self.explicit_config)
    }

    fn config(&self) -> Option<&Path> {
        self.config.is_file().then_some(self.config.as_path())
    }

    /// Edits the configuration file, checking the result parses as the games will read it.
    pub(crate) fn edit_settings(
        &mut self,
        edit: impl FnOnce(&mut serde_json::Map<String, Value>),
    ) -> Result<()> {
        let mut current = self.settings()?;
        let current = current
            .as_object_mut()
            .ok_or("Settings must contain a JSON object.")?;
        edit(current);
        let bytes = serde_json::to_vec_pretty(current)?;
        let mut validated = Value::Object(current.clone());
        if !self.explicit_config {
            alchemii_gui::display::remove_keys(&mut validated);
        }
        serde_json::from_value::<Settings>(validated)?;
        write_host_file(&self.config, &bytes)?;
        Ok(())
    }

    /// The global display preferences, as the settings menu reads them.
    pub(crate) fn display_preferences(&self) -> Result<alchemii_gui::display::Preferences> {
        Ok(alchemii_runtime::desktop::home_display_preferences(
            &self.root.join("config.json"),
            self.config().filter(|_| self.explicit_config),
        )?)
    }

    pub(crate) fn settings(&self) -> Result<Value> {
        self.config()
            .map(|path| Ok(serde_json::from_slice(&fs::read(path)?)?))
            .unwrap_or_else(|| Ok(json!({})))
    }

    pub fn show_library(&mut self) -> Result<()> {
        let settings = self.settings()?;
        let language = settings
            .get("language")
            .and_then(Value::as_u64)
            .and_then(|n| n.try_into().ok());
        let card_bytes = default_card_path(Some(&self.root))?
            .metadata()
            .map(|file| file.len())
            .unwrap_or(0);
        // One tile per game: its newest working play build.
        let mut games = std::collections::BTreeMap::new();
        for entry in library::read(&self.root)? {
            if !entry.ready(&self.host) {
                continue;
            }
            let group = library::group_key(&entry.identity);
            if games
                .get(&group)
                .is_none_or(|old: &library::Entry| old.built < entry.built)
            {
                games.insert(group, entry);
            }
        }
        let entries = games
            .into_iter()
            .map(|(group, entry)| {
                let text = entry.banner.text(Some(language.unwrap_or(1)));
                let name = if text.name.is_empty() {
                    entry.fallback_name()
                } else {
                    text.name.clone()
                };
                Title {
                    key: format!("game:{group}"),
                    name,
                    full_name: text.full_name.clone(),
                    maker: text.maker.clone(),
                    description: text.description.clone(),
                    code: entry.code.clone(),
                    platform: entry.platform.label().to_owned(),
                    banner: entry.banner.rgba.clone(),
                    unavailable: entry.unavailable().map(str::to_owned),
                    last_played: entry
                        .last_played
                        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                        .map(|time| time.as_secs()),
                    saves: entry
                        .title
                        .map(|title| title_save_bytes(&self.root, title).ok())
                        .unwrap_or(Some(card_bytes)),
                    shared_card: entry.title.is_none(),
                }
            })
            .collect::<Vec<_>>();
        self.settings = settings;
        self.view.library(entries, &self.settings)
    }

    pub fn message(&mut self, text: impl std::fmt::Display) -> Result<()> {
        self.view.message(text.to_string());
        Ok(())
    }

    fn start(&mut self, entry: &library::Entry) -> Result<()> {
        if let Some(reason) = entry.unavailable() {
            return self.message(format!("{}: {reason}", entry.code));
        }
        if let Some(refused) = entry.refused() {
            return self.message(refused);
        }
        if self.child.is_some() {
            return self.message("A title is already running.");
        }
        self.launch(entry, From::LastPlace)
    }

    fn launch(&mut self, entry: &library::Entry, from: From) -> Result<()> {
        self.waiting = None;
        let mut command = launcher::command(
            entry,
            &self.root,
            self.config().filter(|_| self.explicit_config),
            self.real_remotes,
        );
        // Not options: a game built before auto-resume would refuse to start with them.
        let menu = entry.title == Some(HOME_TITLE);
        match (self.auto_resume() && !menu, from) {
            (_, From::KeptPlace) => command.env(alchemii_runtime::desktop::RESUME_ENV, "kept"),
            (true, From::LastPlace) => command.env(alchemii_runtime::desktop::RESUME_ENV, "on"),
            (true, _) => command.env(alchemii_runtime::desktop::RESUME_ENV, "fresh"),
            (false, _) => command.env_remove(alchemii_runtime::desktop::RESUME_ENV),
        };
        if from == From::Record {
            recordable(entry)?;
            let folder = recording_folder(&self.root, entry)?;
            command.env(alchemii_runtime::desktop::RECORD_ENV, folder);
        } else {
            command.env_remove(alchemii_runtime::desktop::RECORD_ENV);
        }
        // Its title bar has the choice of the main screen, once there is one.
        if entry.title == Some(HOME_TITLE) {
            command.env(PLACE_ENV, Place::WiiMenu.name());
        } else if self.wii_menu().is_some() {
            command.env(PLACE_ENV, Place::Game(self.main).name());
        } else {
            command.env_remove(PLACE_ENV);
        }
        command.env_remove(alchemii_runtime::desktop::DRIVE_ENV);
        command.env_remove(NOTICE_ENV);
        if menu {
            if let Some(text) = &self.tell {
                command.env(NOTICE_ENV, text);
            }
            let discs = self.discs()?;
            let (names, offered) = drive::offer(&discs, &self.drive);
            command.env(DISCS_ENV, serde_json::to_string(&names)?);
            self.offered = offered;
            let disc = drive::chosen(discs, &self.drive);
            self.inserted = disc.as_ref().map(drive::Inserted::new);
            if let Some(disc) = disc {
                command.env(alchemii_runtime::desktop::DRIVE_ENV, disc.source);
            }
        }
        self.strict = None;
        if entry.window && !self.explicit_config {
            let config = if entry.open_settings {
                self.config.clone()
            } else {
                let settings = library::strict_settings(&self.settings()?);
                let path = self.session.config();
                write_host_file(&path, &serde_json::to_vec_pretty(&settings)?)?;
                self.strict = Some(settings);
                path
            };
            command.arg("--default-config").arg(config);
        }
        if entry.play_v2 {
            command.arg("--play");
        }
        if let Some([x, y]) = self.view.center() {
            command
                .arg("--window-center")
                .arg(x.to_string())
                .arg(y.to_string());
        }
        self.session.attach(&mut command);
        self.view.configure_launch(&mut command, &self.session)?;
        let child = command.spawn()?;
        self.child = Some(child);
        self.playing = Some(Playing {
            identity: library::identity_key(&entry.identity),
            build: entry.key(),
            wii_menu: entry.title == Some(HOME_TITLE),
            name: entry.short_name(),
            source: entry.source.clone(),
            started: Instant::now(),
        });
        self.view.show(false);
        library::mark_played(&self.root, &entry.key())
    }

    /// The `auto_resume` setting (spec 06e section 5), on unless turned off.
    fn auto_resume(&self) -> bool {
        self.settings()
            .ok()
            .and_then(|settings| settings.get("auto_resume")?.as_bool())
            .unwrap_or(true)
    }

    /// Copies what an older build's own HOME menu saved back to the configuration file.
    fn keep_strict_edits(&mut self, given: &Value) -> Result<()> {
        let saved: Value = serde_json::from_slice(&fs::read(self.session.config())?)?;
        let (Some(given), Some(saved)) = (given.as_object(), saved.as_object()) else {
            return Ok(());
        };
        if given == saved {
            return Ok(());
        }
        self.edit_settings(|settings| {
            for (key, value) in saved {
                if given.get(key) != Some(value) {
                    settings.insert(key.clone(), value.clone());
                }
            }
            for key in given.keys().filter(|key| !saved.contains_key(*key)) {
                settings.remove(key);
            }
        })
    }

    fn finish_title(&mut self, status: std::process::ExitStatus) -> Result<()> {
        alchemii_runtime::desktop::trace_handoff("game process ended");
        self.child = None;
        let trouble = ending::Trouble::take(self.session.directory());
        let explained = trouble
            .as_ref()
            .is_some_and(|trouble| trouble.cause == ending::Cause::FormatRefused);
        let playing = self.playing.take();
        let mut ended = hand_over::Ended {
            wii_menu: playing.as_ref().is_some_and(|playing| playing.wii_menu),
            shown: self.view.shown(),
            alchemii: self.view.main_chosen() == Some(MainScreen::Alchemii),
            ..Default::default()
        };
        if !ended.wii_menu
            && let Some(main) = self.view.main_chosen()
        {
            self.main = main;
        }
        if ended.wii_menu
            && let Some(disc) = self.view.disc_chosen()
            && let Some(choice) = self.offered.get(disc)
        {
            self.drive = choice.clone();
        }
        let mut notice = playing.as_ref().and_then(|playing| {
            let ran = trouble::Ran {
                name: &playing.name,
                source: &playing.source,
                shown: self.view.shown(),
                brief: playing.started.elapsed().as_secs() < 10,
            };
            trouble::explain(&ran, status, trouble)
        });
        // Spec 03h section 5.6 counts the menu's failures within a minute.
        let soon = playing
            .as_ref()
            .is_some_and(|playing| playing.started.elapsed().as_secs() < 60);
        if let Some(playing) = playing {
            let seconds = playing.started.elapsed().as_secs();
            library::add_play_time(&self.root, &playing.identity, seconds)?;
            // The app could not load this library, so the tile offers to build the game again.
            // A system that refuses addresses would refuse them to a new build too.
            if let Some(refused) = status.code().and_then(Refused::from_status)
                && refused != Refused::NoRoom
            {
                library::retire(&self.root, &playing.build)?;
                self.view.retired();
            }
        }
        self.settings_back();
        let next = self.session.next(status);
        ended.failed = notice.is_some() || next.is_err();
        ended.next = next.as_ref().ok().copied().flatten();
        if ended.wii_menu {
            ended.again = self.menu_failed && soon;
            self.menu_failed = ended.menu_failed();
        }
        let (then, main) = hand_over::after(self.main, ended);
        self.main = main;
        let title = match then {
            hand_over::Next::Title(title) => Some(title),
            hand_over::Next::WiiMenu => Some(HOME_TITLE),
            hand_over::Next::Home => None,
            hand_over::Next::Quit => {
                self.quit = true;
                return Ok(());
            }
        };
        if then == hand_over::Next::WiiMenu
            && !ended.wii_menu
            && !ended.failed
            && let Err(error) = wii_menu::came_back(&self.root)
        {
            eprintln!("Wii Menu: {error}");
        }
        let error = next.err().map(|error| error.to_string());
        if let Some(title) = title
            && self.closing.is_none()
        {
            match self.way_to(title, ended.wii_menu)? {
                Way::Plays(entry) => {
                    // The Wii Menu fails once without a word, for it is tried again at once,
                    // unless Alchemii stopped it.
                    let text = notice.as_ref().map(|notice| notice.text.clone());
                    let text = text
                        .or_else(|| error.clone())
                        .filter(|_| explained || !ended.wii_menu);
                    if self.start_telling(&entry, text)? {
                        return Ok(());
                    }
                }
                Way::NeedsBuild(waiting) => self.get_ready(waiting),
                Way::Missing(missing) if title != HOME_TITLE => {
                    if self.return_to_wii_menu(Some(missing.text.clone()))? {
                        return Ok(());
                    }
                    notice.get_or_insert(missing);
                }
                Way::Missing(_) => {}
            }
        }
        self.view.show(true);
        self.show_library()?;
        if let Some(notice) = notice {
            self.view.notice(notice);
        } else if let Some(error) = error {
            self.message(error)?;
        }
        Ok(())
    }

    /// Starts `entry`, which says `text` over its picture if it is the Wii Menu. Whether it runs.
    fn start_telling(&mut self, entry: &library::Entry, text: Option<String>) -> Result<bool> {
        self.tell = text;
        let started = self.start(entry);
        let told = self.tell.take();
        started?;
        if self.child.is_none() {
            return Ok(false);
        }
        // It stays to be read after the line over the picture is gone.
        if let Some(text) = told {
            self.view.message(text);
        }
        Ok(true)
    }

    /// How `title` goes on, asked for by the Wii Menu or by another title.
    fn way_to(&self, title: u64, from_wii_menu: bool) -> Result<Way> {
        let disc = self
            .inserted
            .as_ref()
            .filter(|disc| from_wii_menu && disc.is(title));
        let plays = match disc {
            Some(disc) => self.newest(&disc.group).ok(),
            None => launcher::resolve(&self.root, title, true)?,
        };
        if let Some(entry) = plays.filter(|entry| entry.window) {
            return Ok(Way::Plays(Box::new(entry)));
        }
        let known = library::read(&self.root)?
            .into_iter()
            .filter(|entry| match disc {
                Some(disc) => library::group_key(&entry.identity) == disc.group,
                None => entry.title == Some(title),
            })
            .max_by_key(|entry| (entry.source.exists(), entry.built));
        let installed = alchemii_disc::installed::title_record(&self.root, title);
        let source = match &known {
            Some(entry) if entry.source.exists() => entry.source.clone(),
            _ if installed.is_file() => installed,
            Some(entry) => {
                return Ok(Way::Missing(trouble::notice(
                    trouble::missing(&entry.short_name()),
                    vec![format!("Game file: {}", entry.source.display())],
                )));
            }
            None => {
                return Ok(Way::Missing(trouble::notice(
                    "The game wants to start another game that isn’t on your Wii Menu. Add that \
                     one first, then try again."
                        .into(),
                    vec![launcher::missing_title(title)],
                )));
            }
        };
        let name = match known {
            _ if title == HOME_TITLE => "the Wii Menu".into(),
            Some(entry) => entry.short_name(),
            None => library::installed_name(&source).unwrap_or_else(|| "the channel".into()),
        };
        Ok(Way::NeedsBuild(Waiting { source, name }))
    }

    /// Builds a title before anything else, while the player waits for it.
    fn get_ready(&mut self, mut waiting: Waiting) {
        if let Ok(source) = waiting.source.canonicalize() {
            waiting.source = source;
        }
        let source = &waiting.source;
        self.failed.remove(source);
        if !self.building_now(source) {
            let queued = self.queued.iter().position(|job| job.source == *source);
            let job = queued.and_then(|place| self.queued.remove(place));
            self.queued.push_front(job.unwrap_or_else(|| Job {
                source: source.clone(),
                fresh: false,
            }));
        }
        self.waiting = Some(waiting);
        self.view.changed();
    }

    /// What the player waits for.
    pub fn getting_ready(&self) -> Option<GettingReady> {
        let waiting = self.waiting.as_ref()?;
        let (stage, progress) = self.stage(&waiting.source).unwrap_or_default();
        Some(GettingReady {
            name: waiting.name.clone(),
            stage,
            progress,
        })
    }

    /// The player waits no longer, or in vain for the reason in `notice`: back to the main
    /// screen. The build goes on, so the title starts at once the next time.
    pub fn stop_waiting(&mut self, notice: Option<Notice>) -> Result<()> {
        self.waiting = None;
        self.view.changed();
        let text = notice.as_ref().map(|notice| notice.text.clone());
        if !self.return_to_wii_menu(text)?
            && let Some(notice) = notice
        {
            self.view.notice(notice);
        }
        Ok(())
    }

    /// Back to the Wii Menu, which says `text`, after a title it started never ran. False when
    /// it is not the main screen or can't start.
    fn return_to_wii_menu(&mut self, text: Option<String>) -> Result<bool> {
        if self.main != MainScreen::WiiMenu {
            return Ok(false);
        }
        let Some(menu) = self.wii_menu() else {
            return Ok(false);
        };
        if let Err(error) = wii_menu::came_back(&self.root) {
            eprintln!("Wii Menu: {error}");
        }
        self.start_telling(&menu, text)
    }

    fn start_build(&mut self, mut job: Job) -> Result<()> {
        job.source = job.source.canonicalize()?;
        let build = match alchemii_disc::Disc::open(&job.source) {
            Ok(disc) => self
                .root
                .join("games")
                .join(match disc.identity.disc_number {
                    0 => disc.identity.identifier.clone(),
                    n => format!("{}-{}", disc.identity.identifier, n + 1),
                }),
            Err(_) => {
                let digest = Sha256::digest(job.source.as_os_str().as_encoded_bytes());
                let key: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
                self.root.join("builds").join(key)
            }
        };
        fs::create_dir_all(&build)?;
        let build = build.canonicalize()?;
        let progress = build.join("build.progress");
        let _ = fs::remove_file(&progress);
        let log_path = build.join("build.log");
        let log = fs::File::create(&log_path)?;
        let mut command = Command::new(&self.builder);
        // One Cargo target for every home build, so builds after the first are quick.
        if std::env::var_os("CARGO_TARGET_DIR").is_none() {
            command.env("CARGO_TARGET_DIR", build_cache(&self.root));
        }
        command.env("ALCHEMII_PROGRESS", &progress);
        command
            .arg("build")
            .arg(&job.source)
            .arg("--desktop")
            .arg("--storage")
            .arg(&self.root)
            .arg("--out")
            .arg(&build)
            .arg("--register");
        if job.fresh {
            command.arg("--no-cache");
        }
        // Hidden setting: one module per game, played by the native wasm host.
        let wasm = self
            .settings()
            .ok()
            .and_then(|settings| settings.get("wasm_builds")?.as_bool())
            .unwrap_or(false);
        command.arg("--play");
        // Only the game's code: this app plays it (spec 01b).
        if cfg!(unix) && !wasm {
            command.arg("--split");
        }
        // Hidden setting: `"compiler": "llvm"` instead of the default for this system.
        let compiler = self
            .settings()
            .ok()
            .and_then(|settings| Some(settings.get("compiler")?.as_str()?.to_owned()));
        if wasm {
            command.arg("--wasm");
        } else if let Some(compiler) = compiler {
            command.arg("--compiler").arg(compiler);
        }
        if let Some(path) = self.config().filter(|_| self.explicit_config) {
            command.arg("--config").arg(path);
        }
        // Its own process group: closing or relaunching the home menu (or the terminal it
        // came from) never stops a build. `build.pid` lets the next menu adopt it.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0000_0200);
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .spawn()?;
        let pid_file = build.join("build.pid");
        write_host_file(
            &pid_file,
            &serde_json::to_vec(&PidFile {
                pid: child.id(),
                source: job.source.clone(),
            })?,
        )?;
        self.builds.push(Build {
            process: Process::Own(child),
            job,
            log: fs::File::open(log_path)?,
            pid_file,
            stage: ("Reading disc".to_owned(), None),
            stage_read: None,
        });
        self.view.changed();
        Ok(())
    }

    pub fn progress(&mut self) -> Result<()> {
        if let Some(status) = self
            .child
            .as_mut()
            .map(Child::try_wait)
            .transpose()?
            .flatten()
        {
            self.finish_title(status)?;
        }
        let mut index = 0;
        while index < self.builds.len() {
            let build = &mut self.builds[index];
            // `Some(true)`: done and built; `Some(false)`: failed or stopped.
            let status = match &mut build.process {
                Process::Own(child) => child.try_wait()?.map(|status| status.success()),
                Process::Adopted {
                    pid,
                    since,
                    checked,
                } => {
                    if checked.elapsed() < std::time::Duration::from_secs(1) {
                        None
                    } else {
                        *checked = Instant::now();
                        let (pid, since) = (*pid, *since);
                        (!build_alive(pid, &build.job.source)).then(|| {
                            library::read(&self.root).is_ok_and(|entries| {
                                entries.iter().any(|entry| {
                                    entry.source == build.job.source
                                        && entry.ready(&self.host)
                                        && entry.built >= since
                                })
                            })
                        })
                    }
                }
            };
            if build
                .stage_read
                .is_none_or(|read| read.elapsed() >= std::time::Duration::from_millis(500))
            {
                build.stage_read = Some(Instant::now());
                if let Some(dir) = build.pid_file.parent() {
                    let stage = build_stage(dir);
                    if stage != build.stage {
                        build.stage = stage;
                        self.view.changed();
                    }
                }
            }
            if index == 0 {
                let length = build.log.metadata()?.len();
                let position = build.log.stream_position()?;
                if length != position || status.is_some() {
                    build
                        .log
                        .seek(SeekFrom::Start(length.saturating_sub(8000)))?;
                    let mut bytes = Vec::new();
                    build.log.by_ref().take(8000).read_to_end(&mut bytes)?;
                    let log = String::from_utf8_lossy(&bytes).into_owned();
                    let queued = self.queued.len();
                    self.view.log(log, status.is_none(), queued);
                }
            }
            let Some(success) = status else {
                index += 1;
                continue;
            };
            let build = self.builds.remove(index);
            let _ = fs::remove_file(&build.pid_file);
            if success && let Some(out) = build.pid_file.parent() {
                // Off the menu thread: a large game's intermediates are gigabytes.
                let (out, root) = (out.to_owned(), self.root.clone());
                std::thread::spawn(move || {
                    prune_build(&out);
                    sweep_build_cache(&root);
                });
            }
            if !success {
                self.failed.insert(
                    build.job.source.clone(),
                    "Build failed or was stopped".to_owned(),
                );
            }
            self.show_library()?;
            let waiting = self
                .waiting
                .take_if(|waiting| waiting.source == build.job.source);
            if let Some(waiting) = waiting
                && self.closing.is_none()
            {
                let entry = library::read(&self.root)?
                    .into_iter()
                    .filter(|entry| {
                        success && entry.source == build.job.source && entry.ready(&self.host)
                    })
                    .max_by_key(|entry| entry.built);
                match entry {
                    Some(entry) => self.launch(&entry, From::LastPlace)?,
                    None => {
                        let log = build.pid_file.with_file_name("build.log");
                        self.not_ready(&waiting, format!("Build log: {}", log.display()))?;
                    }
                }
            }
        }
        if self.child.is_none()
            && self.closing.is_none()
            && self.builds.is_empty()
            && let Some(job) = self.queued.pop_front()
        {
            let source = job.source.clone();
            if let Err(error) = self.start_build(job) {
                self.failed
                    .insert(source.clone(), "Build could not start".to_owned());
                self.view.changed();
                let Some(waiting) = self.waiting.take_if(|waiting| waiting.source == source) else {
                    return Err(error);
                };
                let details = format!(
                    "The build could not start: {error:#}\nFile: {}",
                    source.display()
                );
                self.not_ready(&waiting, details)?;
            }
        }
        Ok(())
    }

    /// The player waited in vain for this title.
    fn not_ready(&mut self, waiting: &Waiting, details: String) -> Result<()> {
        self.stop_waiting(Some(trouble::notice(
            format!(
                "{} could not be made ready. Start it again to try once more.",
                waiting.name
            ),
            vec![details],
        )))
    }

    /// Plays a game tile (`library::group_key`): its newest working play build.
    pub fn play_game(&mut self, group: &str, from: From) -> Result<()> {
        if self.child.is_some() {
            return self.message("A title is already running.");
        }
        let entry = match self.newest(group) {
            Ok(entry) => entry,
            Err(error) => {
                let details = library::read(&self.root)?
                    .iter()
                    .filter(|entry| library::group_key(&entry.identity) == group)
                    .map(|entry| format!("Game file: {}", entry.source.display()))
                    .collect();
                self.view
                    .notice(trouble::notice(error.to_string(), details));
                return Err(error);
            }
        };
        self.launch(&entry, from)
    }

    /// The games that can be in the Wii Menu's drive, the default first.
    pub fn discs(&self) -> Result<Vec<library::Entry>> {
        let region = wii_menu::region_set(&self.root);
        Ok(drive::fitting(
            library::read(&self.root)?,
            &self.host,
            region,
        ))
    }

    /// The build that plays the Wii Menu, once it is set up.
    pub fn wii_menu(&self) -> Option<library::Entry> {
        launcher::resolve(&self.root, HOME_TITLE, true).ok()?
    }

    /// Whether the title that runs goes back to the Wii Menu when it ends as it should.
    pub fn back_to_wii_menu(&self) -> bool {
        self.view.main_chosen().unwrap_or(self.main) == MainScreen::WiiMenu
            && self
                .playing
                .as_ref()
                .is_some_and(|playing| !playing.wii_menu)
    }

    /// Whether the Wii Menu runs.
    pub fn in_wii_menu(&self) -> bool {
        self.playing
            .as_ref()
            .is_some_and(|playing| playing.wii_menu)
    }

    /// The build a game tile plays.
    pub fn newest(&self, group: &str) -> Result<library::Entry> {
        let (ready, others): (Vec<_>, Vec<_>) = library::read(&self.root)?
            .into_iter()
            .filter(|entry| library::group_key(&entry.identity) == group)
            .partition(|entry| entry.ready(&self.host));
        let newest = |entries: Vec<library::Entry>| entries.into_iter().max_by_key(|e| e.built);
        if let Some(entry) = newest(ready) {
            return Ok(entry);
        }
        let entry = newest(others).ok_or("That game is no longer in the library.")?;
        Err(if !entry.source.exists() {
            trouble::missing(&entry.short_name())
        } else if let Some(refused) = entry.refused() {
            trouble::outdated(&entry.short_name(), &refused)
        } else {
            trouble::outdated(&entry.short_name(), &Refused::Broken(String::new()))
        }
        .into())
    }

    /// Whether `source` is building right now.
    pub fn building_now(&self, source: &Path) -> bool {
        self.builds.iter().any(|build| build.job.source == source)
    }

    /// A building or queued game's stage for its tile, and its progress when known.
    pub fn stage(&self, source: &Path) -> Option<(String, Option<f32>)> {
        if let Some(build) = self.builds.iter().find(|build| build.job.source == source) {
            return Some(build.stage.clone());
        }
        self.queued
            .iter()
            .any(|job| job.source == source)
            .then(|| ("Waiting".to_owned(), None))
    }

    /// Whether `source` is queued or building.
    pub fn pending(&self, source: &Path) -> bool {
        self.building_now(source) || self.queued.iter().any(|job| job.source == source)
    }

    /// Builds `source` in play mode in the background; its tile becomes playable when done.
    pub fn build_in_background(&mut self, source: PathBuf, fresh: bool) {
        if self.pending(&source) {
            return;
        }
        self.failed.remove(&source);
        self.queued.push_back(Job { source, fresh });
        self.view.changed();
    }

    /// Forgets a queued or failed background build.
    pub fn cancel(&mut self, source: &Path) {
        self.queued.retain(|job| job.source != source);
        self.failed.remove(source);
        self.view.changed();
    }
}

/// The builds an earlier home menu started that are still running (`<root>/games/*/build.pid`);
/// stale pid files are removed, and `RuneMenu::schedule` queues those games again.
fn adopt(root: &Path) -> Vec<Build> {
    let Ok(games) = fs::read_dir(root.join("games")) else {
        return Vec::new();
    };
    let mut builds = Vec::new();
    for game in games.flatten() {
        let dir = game.path();
        let pid_file = dir.join("build.pid");
        let Ok(bytes) = fs::read(&pid_file) else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<PidFile>(&bytes) else {
            let _ = fs::remove_file(&pid_file);
            continue;
        };
        if !build_alive(record.pid, &record.source) {
            let _ = fs::remove_file(&pid_file);
            continue;
        }
        let Ok(log) = fs::File::open(dir.join("build.log")) else {
            continue;
        };
        let since = pid_file
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(UNIX_EPOCH);
        builds.push(Build {
            job: Job {
                source: record.source,
                fresh: false,
            },
            process: Process::Adopted {
                pid: record.pid,
                since,
                checked: Instant::now(),
            },
            log,
            pid_file,
            stage: (String::new(), None),
            stage_read: None,
        });
    }
    builds
}

/// The home menu's shared Cargo target: `<library root>/build-cache`, or a per-user cache
/// folder when the library path has a space in it (SDL's build cannot link from there).
/// After a home build succeeds: drops what only a rebuild would use, under each variant
/// folder of `out` (`play-v2`, …). `generated/` is a published copy of the game crate's source
/// (2.5 GB for Melee) that the executable never reads, and `.cache/<stage>-<key>` are the
/// stage intermediates (11 GB for Wii Sports Resort). The rest of `.cache` stays: the game
/// itself writes learned lists there that the next build reads.
fn prune_build(out: &Path) {
    let Ok(variants) = fs::read_dir(out) else {
        return;
    };
    for variant in variants.flatten().map(|entry| entry.path()) {
        if !variant.is_dir() {
            continue;
        }
        let mut freed = remove_tree(&variant.join("generated"));
        // The standalone executable that a game library built after it replaces (spec 01b).
        let time = |path: &Path| path.metadata().and_then(|meta| meta.modified()).ok();
        let standalone = variant.join("alchemii-game");
        if ["dylib", "so"]
            .iter()
            .filter_map(|extension| time(&standalone.with_extension(extension)))
            .any(|library| time(&standalone).is_some_and(|old| old < library))
        {
            freed += remove_tree(&standalone);
        }
        if let Ok(stages) = fs::read_dir(variant.join(".cache")) {
            for entry in stages.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let stage = name.split_once('-').is_some_and(|(stage, _)| {
                    !stage.is_empty() && stage.bytes().all(|b| b.is_ascii_digit())
                });
                if stage {
                    freed += remove_tree(&entry.path());
                }
            }
        }
        if freed > 0 {
            eprintln!(
                "build cleanup: freed {} MB in {}",
                freed >> 20,
                variant.display()
            );
        }
    }
}

/// Bytes under `path` (not following links).
fn tree_size(path: &Path) -> u64 {
    let Ok(meta) = path.symlink_metadata() else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    fs::read_dir(path)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| tree_size(&entry.path()))
                .sum()
        })
        .unwrap_or(0)
}

/// Removes a file or folder; the bytes it held.
fn remove_tree(path: &Path) -> u64 {
    let size = tree_size(path);
    let removed = match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(_) => return 0,
    };
    if removed.is_ok() { size } else { 0 }
}

/// The shared Cargo target's size limit after a sweep.
const BUILD_CACHE_LIMIT: u64 = 4 << 30;

/// Keeps the home builds' shared Cargo target small, and only while no home build is running
/// (another menu's build may be using it): each game's own crate artifacts are dropped (the
/// executable is already copied out), and if the rest (the runtime from this and older
/// alchemii versions) still passes 4 GB, the whole target goes; the next build compiles the
/// runtime again.
fn sweep_build_cache(root: &Path) {
    let busy = fs::read_dir(root.join("games")).is_ok_and(|games| {
        games.flatten().any(|game| {
            fs::read(game.path().join("build.pid"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<PidFile>(&bytes).ok())
                .is_some_and(|record| build_alive(record.pid, &record.source))
        })
    });
    if busy {
        return;
    }
    let cache = build_cache(root);
    let Ok(targets) = fs::read_dir(&cache) else {
        return;
    };
    let mut freed = 0;
    // `<cache>/<profile>` holds the build scripts, `<cache>/<triple>/<profile>` the rest.
    let roots = std::iter::once(cache.clone()).chain(targets.flatten().map(|target| target.path()));
    for profile in roots.flat_map(|root| [root.join("release"), root.join("debug")]) {
        for kind in ["deps", "build", ".fingerprint", "incremental"] {
            let Ok(entries) = fs::read_dir(profile.join(kind)) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("alchemii_game-") || name.starts_with("alchemii-game-") {
                    freed += remove_tree(&entry.path());
                }
            }
        }
    }
    let left = tree_size(&cache);
    if left > BUILD_CACHE_LIMIT {
        freed += remove_tree(&cache);
    }
    if freed > 0 {
        eprintln!(
            "build cache: freed {} MB ({} MB were left)",
            freed >> 20,
            left >> 20
        );
    }
}

fn build_cache(root: &Path) -> PathBuf {
    let cache = root.join("build-cache");
    if !cache.to_string_lossy().contains(char::is_whitespace) {
        return cache;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home {
        Some(home) if cfg!(target_os = "macos") => home.join("Library/Caches/Alchemii/build-cache"),
        Some(home) => home.join(".cache/alchemii/build-cache"),
        None => std::env::temp_dir().join("alchemii-build-cache"),
    }
}

pub(crate) fn run(
    root: &Path,
    config: Option<&Path>,
    message: Option<&str>,
    real_remotes: bool,
) -> Result<()> {
    crate::rune_home::run(root, config, message, real_remotes)
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    #[test]
    fn a_build_counts_its_shards_whichever_compiler_runs() {
        let root = std::env::temp_dir().join(format!("alchemii-stage-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let progress = root.join("build.progress");
        let stage = |done: u8, shards: Option<&str>| {
            let log: String = (1..=done).map(|n| format!("stage {n}: built\n")).collect();
            fs::write(root.join("build.log"), log).unwrap();
            let _ = fs::remove_file(&progress);
            if let Some(shards) = shards {
                fs::write(&progress, shards).unwrap();
            }
            build_stage(&root)
        };
        assert_eq!(stage(2, None), ("Finding code".into(), None));
        // Clang compiles in stage 5, our own code generator in stage 4.
        assert_eq!(stage(3, None), ("Translating".into(), None));
        assert_eq!(stage(4, Some("1 4")), ("Compiling 25%".into(), Some(0.25)));
        assert_eq!(stage(3, Some("1 4")), ("Compiling 25%".into(), Some(0.25)));
        assert_eq!(stage(3, Some("4 4")), ("Linking".into(), Some(1.)));
        assert_eq!(stage(4, Some("1 1")), ("Linking".into(), Some(1.)));
        assert_eq!(stage(5, Some("1 1")), ("Finishing".into(), None));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn older_builds_get_only_the_settings_they_know() {
        let settings = json!({
            "volume": 0.5,
            "dsu_server": {"enabled": true},
            "controller_ports": {},
            "home_button": "game",
            "auto_resume": false,
        });
        assert_eq!(library::strict_settings(&settings), json!({"volume": 0.5}));
    }

    #[test]
    fn prune_and_sweep_keep_the_game_and_learned_lists() {
        let root = std::env::temp_dir().join(format!("alchemii-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let variant = root.join("games/TEST01/play-v2");
        let write = |path: PathBuf, bytes: usize| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, vec![0; bytes]).unwrap();
        };
        write(variant.join("alchemii-game"), 10);
        write(variant.join("generated/src/main.rs"), 100);
        write(variant.join(".cache/1-abc.json"), 100);
        write(variant.join(".cache/4-def/shard.ll"), 100);
        write(variant.join(".cache/not-discovered.json"), 10);
        prune_build(&root.join("games/TEST01"));
        assert!(variant.join("alchemii-game").is_file());
        assert!(variant.join(".cache/not-discovered.json").is_file());
        assert!(!variant.join("generated").exists());
        assert!(!variant.join(".cache/1-abc.json").exists());
        assert!(!variant.join(".cache/4-def").exists());

        let cache = build_cache(&root);
        write(
            cache.join("aarch64-apple-darwin/release/deps/alchemii_game-1/a.o"),
            100,
        );
        write(
            cache.join("aarch64-apple-darwin/release/deps/libalchemii_runtime-1.rlib"),
            100,
        );
        write(cache.join("release/build/alchemii-game-2/out/shard.o"), 100);
        sweep_build_cache(&root);
        assert!(
            !cache
                .join("aarch64-apple-darwin/release/deps/alchemii_game-1")
                .exists()
        );
        assert!(!cache.join("release/build/alchemii-game-2").exists());
        assert!(
            cache
                .join("aarch64-apple-darwin/release/deps/libalchemii_runtime-1.rlib")
                .is_file()
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
