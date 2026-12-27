//! The session API between the desktop game loop and a shell that owns the window
//! (docs/rune-gui-rust.md, "Crates"). The Rune shell (`alchemii-gui-rune`) implements
//! [`WindowHost`] and installs it before `desktop::run`; nothing here links Rune.
//!
//! With a host installed, `desktop::run` runs the guest session on its own thread and hands
//! the main thread to [`WindowHost::run`]. The two sides share one [`HostLink`]:
//! - input: the shell's keyboard, pointer and window state, replacing winit's events;
//! - commands: pause, reset, back to the menu, quit, save and load slots;
//! - events: HOME pressed on a gamepad or Remote, gamepad menu navigation while paused;
//! - frames: the presenter thread's pictures, through a [`FrameSink`].

use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

/// The shell's keyboard, pointer and window state.
#[derive(Clone, Debug, Default)]
pub struct HostInput {
    /// Held keys by binding name (the names `key_name` gives winit keys: lowercase
    /// characters, `left`, `return`, `escape`, `space`, `f1`…).
    pub keys: BTreeSet<String>,
    /// Count edges even when a tap ends before the next guest input poll.
    pub sync_presses: u64,
    /// The cursor in window pixels, while it is over the game.
    pub cursor: Option<[f64; 2]>,
    pub primary: bool,
    pub secondary: bool,
    /// Primary presses so far, with where each one happened (the last one).
    pub primary_presses: u64,
    pub primary_press_at: Option<[f64; 2]>,
    pub focused: bool,
    /// The game area in pixels.
    pub size: [u32; 2],
    /// Pixels per point.
    pub scale: f64,
    /// The window has closed.
    pub closed: bool,
}

/// Emulated Nunchuks (None leaves a Classic Controller alone) and swing in tenths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MotionSettings {
    pub extensions: [Option<bool>; 4],
    pub strength: u8,
}

/// Commands from the shell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HostCommand {
    /// The HOME screen opened (true) or closed (false).
    Pause(bool),
    /// Send one short press and advance the guest behind the open HOME menu.
    SyncUntil(std::time::Instant),
    Reset,
    /// Back to the home menu.
    Menu,
    Quit,
    /// Reset and keep no resume state (spec 06e section 5).
    StartFresh,
    SaveState(u8),
    LoadState(u8),
    SaveRecording,
    /// End the recording of this session (spec 06e section 9) and play on.
    StopRecording,
    SetMotion {
        motion: MotionSettings,
    },
    /// A one-shot pointer action; the session answers with a status line.
    Pointer(PointerAction),
    /// The controller settings were saved (HOME's Controllers pages): the session reads them
    /// again and applies what it can live, answering with a status line.
    ReloadControllers,
    /// How `player` (0–3) holds their phone in this game; remembered with the game.
    SetPose {
        player: u8,
        pose: super::dsu::DsuPose,
    },
    /// Reload the saved display and sound preferences.
    ReloadSettings,
    /// A DSU slot's calibration (the DSU calibration page); the session saves it and
    /// answers with a status line.
    DsuCalibrate {
        server: u8,
        slot: u8,
        action: DsuCalibration,
    },
}

/// The DSU calibration page's steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DsuCalibration {
    /// Learn the motion sign from the pad held still.
    MotionSign,
    /// The touch pad's corners, as touched.
    Bounds([u16; 2], [u16; 2]),
}

/// The files and launch overrides used by the running session's settings.
#[cfg(feature = "window-shell")]
#[derive(Clone)]
pub struct SettingsContext {
    pub user: std::path::PathBuf,
    pub config: std::path::PathBuf,
    pub explicit_config: Option<std::path::PathBuf>,
    pub legacy: std::path::PathBuf,
    pub identity: Option<alchemii_gui::display::Identity>,
    pub flags: alchemii_gui::display::Values,
    pub capabilities: alchemii_gui::display::Capabilities,
    pub storage: std::path::PathBuf,
    pub volume_override: Option<f32>,
    pub mute_override: bool,
    pub disc_memory_override: bool,
    /// Rune configures the native swap chain when the game window opens.
    pub startup_vsync: bool,
    pub is_wii: bool,
}

#[cfg(feature = "window-shell")]
impl SettingsContext {
    pub fn display(&self) -> Result<alchemii_gui::display::Preferences, String> {
        super::preferences::load_at(
            &self.user,
            &self.legacy,
            self.explicit_config.as_deref(),
            self.flags.clone(),
            self.identity.as_ref(),
        )
    }

    pub fn save_display(
        &self,
        edits: &alchemii_gui::display::Edits,
        all_games: bool,
    ) -> Result<(), String> {
        let identity = self.identity.as_ref().filter(|_| !all_games);
        super::preferences::edit(&self.user, |settings| {
            alchemii_gui::display::update(settings, identity, edits);
        })
    }
}

/// The running session's controllers as HOME's Controllers pages show them, refreshed by
/// the session about twice a second.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControllerStatus {
    /// The settings file the session reads its controller settings from.
    pub config: Option<std::path::PathBuf>,
    /// The `--config` file, which can override the DSU servers (spec 06c §1).
    pub explicit_config: Option<std::path::PathBuf>,
    /// The per-user settings file, which holds the DSU servers.
    pub user_settings: Option<std::path::PathBuf>,
    /// Connected game controllers by position.
    pub gamepads: Vec<Option<alchemii_gui::ports::Gamepad>>,
    /// Real Remotes connected, by driver slot.
    pub real_remotes: [bool; 4],
    /// The session drives real Remotes (the `real_remotes` setting was on at start).
    pub real_remote_support: bool,
    /// The configured DSU servers' live status.
    pub dsu: Vec<super::dsu::DsuServerStatus>,
    /// Each server's slots' touch positions, for the DSU calibration page.
    pub dsu_touch: Vec<[Option<[u16; 2]>; 4]>,
    /// The `--config` file sets the DSU servers, so they can't be changed here.
    pub dsu_overridden: bool,
    /// How each player holds their phone in this game, where they chose (spec 06d §3).
    pub poses: [Option<super::dsu::DsuPose>; 4],
    /// What each Remote has plugged in right now, as the game sees it; none in a GameCube game.
    pub extensions: [Option<&'static str>; 4],
    /// Remotes with an explicit `--remote-N-motion-plus` launch option.
    pub motion_plus_override: [bool; 4],
}

pub use alchemii_gui::calibration::*;

/// The pointer actions HOME's controller page offers (the in-game menu's one-shot entries).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerAction {
    /// Back to the default mouse-to-picture pointer mapping.
    ResetCalibration,
    /// Forget the automatic calibration's learned mapping.
    ClearAutomatic,
    /// Point the DSU pointer at the middle of the screen.
    RecenterDsu,
}

/// Menu navigation from a gamepad while the HOME screen is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Navigate {
    Left,
    Right,
    Up,
    Down,
    Select,
    Back,
    /// The pad's menu button (Start, Options or −).
    Menu,
    /// The shoulder buttons: the previous and next page.
    PageLeft,
    PageRight,
}

/// Events for the shell.
#[derive(Clone, Debug, PartialEq)]
pub enum HostEvent {
    /// HOME on a Remote or Guide on a gamepad.
    Home,
    Navigate(Navigate),
    /// Where a phone points while the HOME screen is open, in window fractions, or beside it.
    Point(Option<[f32; 2]>),
    Status(String),
}

/// What the session can do; the shell greys out the rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Abilities {
    /// A dedicated USB radio can deliver a short console SYNC press.
    pub usb_sync: bool,
    /// The core can save and load state slots.
    pub save_states: bool,
}

/// The session's speed figures (spec 06 section 4), refreshed twice a second while the guest
/// runs. Reading them takes one uncontended lock, cheap enough for an overlay every frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SessionStats {
    /// Guest seconds per host second (1.0 is full speed).
    pub speed: f64,
    /// Guest fields per host second.
    pub fields_per_second: f64,
    /// Host milliseconds per guest field.
    pub field_ms: f64,
    /// Queued audio in milliseconds.
    pub audio_ms: f64,
    /// Share of guest instructions run by the fallback executor, 0…1.
    pub fallback: f64,
}

/// Receives the presenter thread's pictures.
pub trait FrameSink: Send + Sync {
    /// A full-window menu owns presentation. Discard covered pictures
    /// instead of queueing retries for the presenter.
    fn covered(&self) -> bool {
        false
    }
    /// BGRA8 rows of `pitch` bytes.
    fn bytes(&self, width: u32, height: u32, pitch: usize, bgra: Vec<u8>);

    /// An IOSurface the GPU writes; the frame says when.
    #[cfg(all(target_os = "macos", feature = "gpu"))]
    fn metal(&self, frame: alchemii_metal::export::ExportedFrame);
}

/// The shell side of the window: it takes the main thread until the window closes.
pub trait WindowHost: Send + Sync {
    fn run(&self, link: Arc<HostLink>) -> Result<(), String>;
}

static HOST: OnceLock<Box<dyn WindowHost>> = OnceLock::new();

/// Makes `desktop::run` open its window through `host` instead of winit.
pub fn install(host: Box<dyn WindowHost>) {
    let _ = HOST.set(host);
}

pub(super) fn installed() -> Option<&'static dyn WindowHost> {
    HOST.get().map(Box::as_ref)
}

type Waker = Box<dyn Fn() + Send + Sync>;

/// The state both sides share.
pub struct HostLink {
    title: String,
    input: Mutex<HostInput>,
    changed: Condvar,
    commands: Mutex<VecDeque<HostCommand>>,
    events: Mutex<VecDeque<HostEvent>>,
    waker: Mutex<Option<Waker>>,
    sink: Mutex<Option<Arc<dyn FrameSink>>>,
    abilities: Mutex<Abilities>,
    slots: Mutex<Vec<Option<u64>>>,
    #[cfg(feature = "window-shell")]
    pub(super) pictures: Arc<super::state_pictures::Pictures>,
    stopped: Mutex<bool>,
    leaving: Mutex<Option<u64>>,
    stats: Mutex<Option<SessionStats>>,
    motion: Mutex<Option<MotionSettings>>,
    calibration: Mutex<CalibrationState>,
    calibrations: Mutex<VecDeque<CalibrationAction>>,
    controllers: Mutex<Option<ControllerStatus>>,
    #[cfg(feature = "window-shell")]
    settings: std::sync::OnceLock<SettingsContext>,
    picture_size: Mutex<Option<[usize; 2]>>,
    #[cfg(feature = "window-shell")]
    shown: Mutex<Option<alchemii_gui::display::Shown>>,
    recording: Mutex<Option<u64>>,
}

impl HostLink {
    pub fn new(title: impl Into<String>) -> Self {
        HostLink {
            title: title.into(),
            input: Mutex::new(HostInput {
                focused: true,
                scale: 1.0,
                ..HostInput::default()
            }),
            changed: Condvar::new(),
            commands: Mutex::default(),
            events: Mutex::default(),
            waker: Mutex::default(),
            sink: Mutex::default(),
            abilities: Mutex::default(),
            slots: Mutex::default(),
            #[cfg(feature = "window-shell")]
            pictures: Arc::default(),
            stopped: Mutex::new(false),
            leaving: Mutex::default(),
            stats: Mutex::default(),
            motion: Mutex::default(),
            calibration: Mutex::default(),
            calibrations: Mutex::default(),
            controllers: Mutex::default(),
            #[cfg(feature = "window-shell")]
            settings: Default::default(),
            picture_size: Mutex::default(),
            #[cfg(feature = "window-shell")]
            shown: Mutex::default(),
            recording: Mutex::default(),
        }
    }

    /// The session's controllers as it last published them; None before it starts.
    pub fn controllers(&self) -> Option<ControllerStatus> {
        lock(&self.controllers).clone()
    }

    /// Publishes the controllers; wakes the shell when they changed.
    pub fn set_controllers(&self, status: ControllerStatus) {
        let mut current = lock(&self.controllers);
        if current.as_ref() != Some(&status) {
            *current = Some(status);
            drop(current);
            self.wake();
        }
    }

    #[cfg(feature = "window-shell")]
    pub fn settings_context(&self) -> Option<&SettingsContext> {
        self.settings.get()
    }

    #[cfg(feature = "window-shell")]
    pub fn set_settings_context(&self, context: SettingsContext) {
        let _ = self.settings.set(context);
    }

    pub fn picture_size(&self) -> Option<[usize; 2]> {
        *lock(&self.picture_size)
    }

    #[cfg(feature = "window-shell")]
    pub fn set_picture_size(&self, size: [usize; 2]) {
        *lock(&self.picture_size) = Some(size);
    }

    /// The last picture's size at the rendering scale, and its place in the window's pixels.
    #[cfg(feature = "window-shell")]
    pub fn shown(&self) -> Option<alchemii_gui::display::Shown> {
        *lock(&self.shown)
    }

    #[cfg(feature = "window-shell")]
    pub fn set_shown(&self, picture: [usize; 2], [_, _, width, height]: [f32; 4]) {
        *lock(&self.shown) = Some(alchemii_gui::display::Shown {
            picture: picture.map(|v| v as u32),
            output: [width, height].map(|v| v.round() as u32),
        });
    }

    /// How many seconds of play the session has recorded, while it records.
    pub fn recording(&self) -> Option<u64> {
        *lock(&self.recording)
    }

    pub fn set_recording(&self, seconds: Option<u64>) {
        let before = std::mem::replace(&mut *lock(&self.recording), seconds);
        if before != seconds {
            self.wake();
        }
    }

    pub fn motion(&self) -> Option<MotionSettings> {
        *lock(&self.motion)
    }
    pub fn set_motion(&self, motion: MotionSettings) {
        *lock(&self.motion) = Some(motion);
    }

    /// Sends a calibration step to the session.
    pub fn calibrate(&self, action: CalibrationAction) {
        lock(&self.calibrations).push_back(action);
        self.changed.notify_all();
    }

    pub(super) fn take_calibrations(&self) -> Vec<CalibrationAction> {
        lock(&self.calibrations).drain(..).collect()
    }

    /// The pointer calibration as the session last published it.
    pub fn calibration(&self) -> CalibrationState {
        lock(&self.calibration).clone()
    }

    /// Publishes the calibration; wakes the shell when it changed.
    pub fn set_calibration(&self, state: CalibrationState) {
        let mut current = lock(&self.calibration);
        if *current != state {
            *current = state;
            drop(current);
            self.wake();
        }
    }

    /// The latest speed figures, once the guest has run for half a second.
    pub fn stats(&self) -> Option<SessionStats> {
        *self.stats.lock().expect("host stats lock")
    }

    pub fn set_stats(&self, stats: SessionStats) {
        *self.stats.lock().expect("host stats lock") = Some(stats);
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    // Shell side.

    /// Lets the session wake the shell when an event or the end of the session arrives.
    pub fn set_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        *lock(&self.waker) = Some(Box::new(waker));
    }

    /// Where pictures go. Set before the session's first field.
    pub fn set_sink(&self, sink: Arc<dyn FrameSink>) {
        *lock(&self.sink) = Some(sink);
    }

    /// Updates the input snapshot and wakes the session.
    pub fn update(&self, edit: impl FnOnce(&mut HostInput)) {
        edit(&mut lock(&self.input));
        self.changed.notify_all();
    }

    pub fn command(&self, command: HostCommand) {
        if stats() {
            eprintln!("link {:p}: command {command:?}", self);
        }
        lock(&self.commands).push_back(command);
        self.changed.notify_all();
    }

    pub fn take_events(&self) -> Vec<HostEvent> {
        lock(&self.events).drain(..).collect()
    }

    pub fn abilities(&self) -> Abilities {
        *lock(&self.abilities)
    }

    /// When each state slot was saved (Unix milliseconds), none for an empty one.
    pub fn slots(&self) -> Vec<Option<u64>> {
        lock(&self.slots).clone()
    }

    pub fn set_abilities(&self, abilities: Abilities) {
        *lock(&self.abilities) = abilities;
        self.wake();
    }

    /// The small picture of a slot's state, when it was saved with one.
    #[cfg(feature = "window-shell")]
    pub fn slot_picture(&self, slot: u8) -> Option<std::path::PathBuf> {
        let created = self
            .slots()
            .get(usize::from(slot).checked_sub(1)?)
            .copied()??;
        self.pictures.path(slot, created)
    }

    /// Counts the slot pictures written so far.
    #[cfg(feature = "window-shell")]
    pub fn pictures_written(&self) -> u64 {
        self.pictures.written()
    }

    /// Makes `frame` (BGRA rows and their pitch) the picture a saved slot waits for. Copying
    /// happens here; scaling and writing on a thread of its own.
    #[cfg(feature = "window-shell")]
    #[cold]
    pub(super) fn keep_picture(
        self: &Arc<Self>,
        size: [u32; 2],
        frame: impl FnOnce() -> (Vec<u8>, usize),
    ) {
        let Some(job) = self.pictures.take() else {
            return;
        };
        let (bgra, pitch) = frame();
        let link = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("state picture".into())
            .spawn(
                move || match super::state_pictures::write(&job, &bgra, pitch, size) {
                    Ok(()) => {
                        link.pictures.finished();
                        link.wake();
                    }
                    Err(error) => eprintln!("state picture: {error}"),
                },
            );
        if let Err(error) = spawned {
            eprintln!("state picture: {error}");
        }
    }

    pub fn set_slots(&self, slots: Vec<Option<u64>>) {
        *lock(&self.slots) = slots;
        self.wake();
    }

    /// The session has ended; the shell should close.
    pub fn stopped(&self) -> bool {
        *lock(&self.stopped)
    }

    /// The title that comes after this game, once the game has stopped for it. Its place and
    /// its saves are still being written until [`Self::stopped`].
    pub fn leaving(&self) -> Option<u64> {
        *lock(&self.leaving)
    }

    // Session side (public for the shell's tests).

    pub fn leave(&self, title: u64) {
        *lock(&self.leaving) = Some(title);
        self.wake();
    }

    pub fn input(&self) -> HostInput {
        lock(&self.input).clone()
    }

    /// Waits up to `timeout` for new input or a command.
    pub(super) fn wait(&self, timeout: Duration) {
        let started = std::time::Instant::now();
        let input = lock(&self.input);
        let locked = started.elapsed();
        let pending = lock(&self.commands).len() + lock(&self.calibrations).len();
        if pending == 0 {
            let _ = self.changed.wait_timeout(input, timeout);
        } else {
            drop(input);
        }
        let total = started.elapsed();
        if total >= Duration::from_millis(50) && stats() {
            eprintln!(
                "link {:p}: wait took {total:?} (input lock {locked:?}, {pending} pending)",
                self
            );
        }
    }

    /// Commands queued and not yet taken, and whether the input lock is free; `None` while
    /// the command queue is locked (diagnostics only, never blocks).
    pub fn pending(&self) -> Option<(usize, bool)> {
        let commands = self.commands.try_lock().ok()?.len();
        Some((commands, self.input.try_lock().is_ok()))
    }

    pub fn take_commands(&self) -> Vec<HostCommand> {
        let commands: Vec<_> = lock(&self.commands).drain(..).collect();
        if !commands.is_empty() && stats() {
            eprintln!("link {:p}: took {commands:?}", self);
        }
        commands
    }

    pub fn event(&self, event: HostEvent) {
        lock(&self.events).push_back(event);
        self.wake();
    }

    /// Only the Metal export reads it so far; the Vulkan and software byte paths off macOS
    /// are still to come (docs/rune-gui-rust.md, slice 7).
    #[cfg_attr(not(all(target_os = "macos", feature = "gpu")), allow(dead_code))]
    pub(super) fn sink(&self) -> Option<Arc<dyn FrameSink>> {
        lock(&self.sink).clone()
    }

    pub(super) fn stop(&self) {
        *lock(&self.stopped) = true;
        self.wake();
    }

    /// Wakes the shell without an event: while the guest is paused nothing else does, and the
    /// shell's own timers (the clock, animations, its poll) otherwise stall in the event loop.
    pub(super) fn tick(&self) {
        self.wake();
    }

    fn wake(&self) {
        if let Some(waker) = &*lock(&self.waker) {
            waker();
        }
    }
}

/// `ALCHEMII_RUNE_STATS`, read once: the link's diagnostics.
fn stats() -> bool {
    static STATS: OnceLock<bool> = OnceLock::new();
    *STATS.get_or_init(|| std::env::var_os("ALCHEMII_RUNE_STATS").is_some())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// Phones and DSU pads in a menu: the navigation of [`MenuPads`], and where they point.
#[derive(Default)]
pub struct MenuPhones {
    navigation: alchemii_gui::pads::PadNavigation,
    epoch: Option<std::time::Instant>,
    point: Option<Option<[f32; 2]>>,
}

impl MenuPhones {
    /// The navigation since the last poll, and the pointer if it moved.
    #[allow(clippy::type_complexity)]
    pub fn poll(
        &mut self,
        dsu: &mut super::dsu::DsuManager,
        now: std::time::Instant,
    ) -> (Vec<Navigate>, Option<Option<[f32; 2]>>) {
        let sample = dsu.menu_sample();
        let epoch = *self.epoch.get_or_insert(now);
        let steps = self.navigation.step(
            sample.pads.iter().map(|values| &values[..]),
            now.saturating_duration_since(epoch),
        );
        let moved = sample.point.filter(|_| sample.point != self.point);
        self.point = sample.point;
        (
            steps
                .into_iter()
                .map(super::pad_navigation::navigate)
                .collect(),
            moved,
        )
    }

    /// The menu closed: what is held or pointed at now is not for the next one.
    pub fn close(&mut self, dsu: &mut super::dsu::DsuManager) {
        dsu.menu_closed();
        *self = Self::default();
    }
}

/// Gamepad navigation for a shell's own menus (the home menu and its settings), outside a game:
/// D-pad and left stick move with key-like repeat, A selects, B goes back.
pub struct MenuPads {
    pads: super::pads::Pads,
    navigation: super::pad_navigation::PadNavigation,
}

impl MenuPads {
    pub fn open() -> Result<Self, String> {
        Ok(Self {
            pads: super::pads::Pads::open(Vec::new())?,
            navigation: super::pad_navigation::PadNavigation::default(),
        })
    }

    /// The connected controllers by position, for the Controllers screen (spec 06d).
    pub fn devices(&self) -> Vec<Option<alchemii_gui::ports::Gamepad>> {
        self.pads.devices()
    }

    pub fn unmapped(&self) -> Vec<(u32, String, bool)> {
        self.pads.unmapped()
    }
    pub fn learn(&mut self, id: u32) -> Result<(), String> {
        self.pads.learn(id)
    }
    pub fn forget(&mut self, id: u32) -> Result<(), String> {
        self.pads.forget(id)
    }
    pub fn is_learning(&self) -> bool {
        self.pads.is_learning()
    }
    pub fn learning(&mut self) -> (String, String) {
        self.pads.learning()
    }
    pub fn skip(&mut self) {
        self.pads.skip();
    }
    pub fn cancel(&mut self) {
        self.pads.cancel();
    }

    /// Polls the controllers; returns the navigation since the last poll.
    pub fn poll(&mut self) -> Vec<Navigate> {
        self.pads.poll();
        if self.pads.is_learning() {
            return Vec::new();
        }
        for line in self.pads.drain_logs() {
            println!("{line}");
        }
        let samples: Vec<_> = (0..super::pads::SLOTS)
            .map(|slot| self.pads.sample(slot))
            .collect();
        self.navigation.step(&samples, std::time::Instant::now())
    }
}
