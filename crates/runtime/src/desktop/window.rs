//! The desktop window on macOS, Linux and Windows (spec 09 section 3): a `winit` window
//! drawn with Metal on macOS and Vulkan elsewhere, keyboard and pointer from `winit`, controllers from SDL3, audio from
//! `cpal`, and real Wii Remotes from the platform's transport.

#[cfg(test)]
mod dsu_tests;
mod home_button;
#[cfg(all(test, not(target_os = "macos")))]
mod size_tests;

use super::dsu::{DsuFrameSample, DsuManager};
use super::host::{
    CalibrationAction, CalibrationScreen, CalibrationStage, CalibrationState, HostCommand,
    HostEvent, HostLink, MarkPicture, SessionStats as HostSessionStats,
};
use super::input_record::InputRecorder;
use super::motion::{GamepadMotion, MotionProcessor};
use super::pads::{PadSample, Pads, SLOTS};
use super::players;
use super::pointer_calibration::{self as calibration, ButtonGate, Calibration};
use super::pointer_input::{self, MouseRemote};
use super::presentation::{FieldTime, FramePacing, Pacer};
use super::remotes::{self, RealRemotes};
use super::session::{BootRequest, Guest, SessionMachine};
use super::storage::{StorageArea, persist};
use super::{Arguments, Config, Disc, DisplayWidescreen, HardwareConfig, Host, Stop};
use super::{gpu::picture_bounds, screen::Screen};
use crate::{Controller, Frame, Switches};
use alchemii_gui::{display, ports};
use alchemii_wii::{remote, storage::Change};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    rc::Rc,
    sync::{
        Arc, Condvar, Mutex, WaitTimeoutResult,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, KeyEvent, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop},
    keyboard::{Key, KeyLocation, NamedKey, PhysicalKey},
    platform::{
        modifier_supplement::KeyEventExtModifierSupplement,
        pump_events::{EventLoopExtPumpEvents, PumpStatus},
    },
    window::{Window, WindowId},
};

/// The name a key goes by in the bindings (README): the character it types without
/// modifiers, lowercased, or the name of a special key. This is what the earlier macOS
/// window used, so bindings keep their meaning.
fn key_name(event: &KeyEvent) -> Option<String> {
    let named = |key: NamedKey| {
        Some(match key {
            NamedKey::ArrowLeft => "left",
            NamedKey::ArrowRight => "right",
            NamedKey::ArrowDown => "down",
            NamedKey::ArrowUp => "up",
            NamedKey::Tab => "tab",
            NamedKey::Enter => "return",
            NamedKey::Escape => "escape",
            NamedKey::Space => "space",
            NamedKey::Backspace => "backspace",
            NamedKey::F1 => "f1",
            NamedKey::F2 => "f2",
            NamedKey::F3 => "f3",
            NamedKey::F4 => "f4",
            NamedKey::F5 => "f5",
            NamedKey::F6 => "f6",
            NamedKey::F7 => "f7",
            NamedKey::F8 => "f8",
            NamedKey::F9 => "f9",
            NamedKey::F10 => "f10",
            NamedKey::F11 => "f11",
            NamedKey::F12 => "f12",
            _ => return None,
        })
    };
    match event.key_without_modifiers() {
        Key::Named(NamedKey::Space) => Some("space".into()),
        Key::Named(NamedKey::Shift) => Some(
            match event.location {
                KeyLocation::Right => "shift_right",
                _ => "shift_left",
            }
            .into(),
        ),
        Key::Named(key) => named(key).map(str::to_string),
        Key::Character(text) if text.as_str() == " " => Some("space".into()),
        Key::Character(text) => Some(text.to_lowercase()),
        _ => None,
    }
}

/// Keyboard, pointer and window state gathered from `winit` events on the main thread.
#[derive(Default)]
struct Shell {
    /// Where to centre the window: the launcher's centre in screen points (spec 07 section 2).
    center: Option<[f64; 2]>,
    window: Option<Arc<Window>>,
    error: Option<String>,
    keys: HashMap<PhysicalKey, String>,
    /// The mouse as Remote 1 (`pointer_input`, shared with the other shells).
    mouse: MouseRemote,
    focused: bool,
    closed: bool,
    /// The shell that owns the window instead of winit (docs/rune-gui-rust.md), and what it
    /// last reported.
    host: Option<Arc<HostLink>>,
    host_keys: BTreeSet<String>,
    host_size: [u32; 2],
    host_scale: f64,
    host_presses: u64,
    sync_presses: u64,
}

impl Shell {
    fn key(&self, name: &str) -> bool {
        self.keys.values().any(|key| key == name) || self.host_keys.contains(name)
    }

    fn size(&self) -> [u32; 2] {
        let hosted = [self.host_size[0].max(1), self.host_size[1].max(1)];
        self.window.as_ref().map_or(hosted, |window| {
            let size = window.inner_size();
            [size.width.max(1), size.height.max(1)]
        })
    }

    /// The picture in window pixels.
    fn bounds(&self, wide: bool) -> [f32; 4] {
        picture_bounds(self.size(), wide)
    }

    /// Waits up to `timeout` for the host's input, then takes its snapshot: the host's
    /// replacement for winit's events.
    fn pump_host(&mut self, timeout: Duration) {
        let Some(link) = self.host.clone() else {
            return;
        };
        link.wait(timeout);
        let input = link.input();
        self.host_keys = input.keys;
        self.sync_presses = input.sync_presses;
        match input.cursor {
            Some(cursor) => self.mouse.moved(cursor),
            None => self.mouse.left(),
        }
        self.mouse.focus(input.focused);
        let mut buttons = 0;
        if input.primary {
            buttons |= remote::Buttons::A;
        }
        if input.secondary {
            buttons |= remote::Buttons::B;
        }
        self.mouse
            .set_buttons(if input.focused { buttons } else { 0 });
        if input.primary_presses != self.host_presses {
            self.host_presses = input.primary_presses;
            self.mouse.primary_press(input.primary_press_at);
        }
        if self.focused && !input.focused {
            self.host_keys.clear();
        }
        self.focused = input.focused;
        self.closed |= input.closed;
        self.host_size = input.size;
        self.host_scale = input.scale;
    }

    fn pointer(&self, wide: bool) -> Option<[f32; 2]> {
        self.mouse.pointer(self.bounds(wide))
    }
}

/// The top-left corner that centres a 640 × 480 window on `[x, y]`, the home window's centre
/// in logical screen coordinates.
fn centred(_: &ActiveEventLoop, [x, y]: [f64; 2]) -> Option<winit::dpi::LogicalPosition<f64>> {
    (x.is_finite() && y.is_finite()).then(|| winit::dpi::LogicalPosition::new(x - 320.0, y - 240.0))
}

impl ApplicationHandler for Shell {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let mut attributes = Window::default_attributes()
            .with_title("Alchemii")
            .with_inner_size(LogicalSize::new(640.0, 480.0));
        if let Some(position) = self.center.and_then(|center| centred(event_loop, center)) {
            attributes = attributes.with_position(position);
        }
        match event_loop.create_window(attributes) {
            Ok(window) => {
                self.focused = window.has_focus();
                self.mouse.focus(self.focused);
                self.window = Some(Arc::new(window));
            }
            Err(error) => self.error = Some(format!("could not open desktop window: {error}")),
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => self.closed = true,
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                self.mouse.focus(focused);
                if !focused {
                    self.keys.clear();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => match event.state {
                ElementState::Pressed => {
                    if let Some(name) = key_name(&event) {
                        if name == "f8"
                            && !event.repeat
                            && !self.keys.contains_key(&event.physical_key)
                        {
                            self.sync_presses += 1;
                        }
                        self.keys.insert(event.physical_key, name);
                    }
                }
                ElementState::Released => {
                    self.keys.remove(&event.physical_key);
                }
            },
            WindowEvent::MouseInput { button, state, .. } => {
                let bit = match button {
                    MouseButton::Left => remote::Buttons::A,
                    MouseButton::Right => remote::Buttons::B,
                    _ => 0,
                };
                self.mouse.button(bit, state == ElementState::Pressed);
            }
            WindowEvent::CursorMoved { position, .. } => self.mouse.moved([position.x, position.y]),
            WindowEvent::CursorLeft { .. } => self.mouse.left(),
            _ => {}
        }
    }
}

#[derive(Clone)]
struct DesktopHost(
    Rc<RefCell<Display>>,
    Rc<RefCell<Vec<Change>>>,
    Option<super::audio::device::Queue>,
    Option<Rc<RefCell<InputRecorder>>>,
);

/// One player's sampled input: slot 1 is the keyboard plus the first controller, slots 2–4
/// are further controllers in the order they connected (spec 09 section 3).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Player {
    controller: Controller,
    remote_buttons: remote::Buttons,
    extension: remote::ExtensionInput,
    acceleration: [f32; 3],
    has_controller: bool,
    has_remote: bool,
    /// `Some(point)` when a fresh DSU slot owns this Remote's pointer (even if `point` is `None`).
    dsu_pointer: Option<Option<[f32; 2]>>,
    dsu_owns_gc: bool,
    dsu_owns_remote: bool,
}

impl Default for Player {
    fn default() -> Self {
        Self {
            controller: Controller::default(),
            remote_buttons: remote::Buttons(0),
            extension: remote::ExtensionInput::default(),
            acceleration: [0.0, 0.0, 1.0],
            has_controller: true,
            has_remote: true,
            dsu_pointer: None,
            dsu_owns_gc: false,
            dsu_owns_remote: false,
        }
    }
}

fn keyboard_only() -> [Option<Player>; SLOTS] {
    [Some(Player::default()), None, None, None]
}

struct WindowField {
    frame: Arc<Frame>,
    previous: Option<Arc<Frame>>,
    wide: bool,
}

struct Display {
    /// The storage area, for copies of saves.
    storage: Option<std::path::PathBuf>,
    radio: Option<Arc<dyn crate::hw::Radio>>,
    transport: Option<VecDeque<String>>,
    players: [Option<Player>; SLOTS],
    pointer: Option<[f32; 2]>,
    mouse_buttons: u16,
    real_remotes: [Option<remote::Input>; 4],
    /// Remotes that use a real one's own accessory, and the connection to it while there is one
    /// (spec 03f section 6).
    own_accessories: [bool; 4],
    accessories: [Option<remote::Accessory>; 4],
    latched_accessories: [Option<remote::Accessory>; 4],
    home_pulses: [u8; SLOTS],
    latched_field: Option<u64>,
    latched_remote_field: Option<u64>,
    calibration: Option<Arc<Mutex<Calibration>>>,
    core_hz: u32,
    latched_controllers: [Option<Controller>; SLOTS],
    latched_remotes: [Option<remote::Input>; 4],
    /// Changed extensions and MotionPlus the recorder has not seen.
    pending_extensions: [Option<(remote::ExtensionKind, bool)>; 4],
    /// While play is recorded, what the Remotes should have plugged: the machine plugs it at
    /// its next input poll, which is where a replay does.
    plugs: [Option<(remote::ExtensionKind, bool)>; 4],
    reset: bool,
    wide: bool,
    frame: Option<WindowField>,
    previous: Option<(Arc<Frame>, bool)>,
    gc_rumble: [bool; SLOTS],
    wii_rumble: [bool; 4],
    last_rumble_was_remote: [bool; SLOTS],
    rumble: [Option<bool>; SLOTS],
    remote_output: [Option<(u8, bool)>; 4],
    log: Vec<String>,
    /// `--stats`: also print transport lines on stdout.
    log_transport: bool,
}

impl Default for Display {
    fn default() -> Self {
        Self {
            storage: None,
            radio: None,
            transport: None,
            players: keyboard_only(),
            pointer: None,
            mouse_buttons: 0,
            real_remotes: [None; 4],
            own_accessories: [false; 4],
            accessories: Default::default(),
            latched_accessories: Default::default(),
            home_pulses: [0; SLOTS],
            latched_field: None,
            latched_remote_field: None,
            calibration: None,
            core_hz: 1,
            latched_controllers: [None; SLOTS],
            latched_remotes: [None; 4],
            pending_extensions: [None; 4],
            plugs: [None; 4],
            reset: false,
            wide: false,
            frame: None,
            previous: None,
            gc_rumble: [false; SLOTS],
            wii_rumble: [false; 4],
            last_rumble_was_remote: [false; SLOTS],
            rumble: [None; SLOTS],
            remote_output: [None; 4],
            log: Vec::new(),
            log_transport: false,
        }
    }
}

impl Display {
    fn gc_uses_pad(&self, index: usize) -> bool {
        !self.players[index].is_some_and(|p| p.dsu_owns_gc)
    }

    fn remote_uses_pad(&self, index: usize) -> bool {
        self.real_remotes[index].is_none()
            && !self.own_accessories[index]
            && !self.players[index].is_some_and(|p| p.dsu_owns_remote)
    }

    fn pad_rumbling(&self, index: usize) -> bool {
        let gc_uses_pad = self.gc_uses_pad(index);
        if self.remote_uses_pad(index) && (!gc_uses_pad || self.last_rumble_was_remote[index]) {
            self.wii_rumble[index]
        } else {
            gc_uses_pad && self.gc_rumble[index]
        }
    }

    fn update_rumble(&mut self, index: usize, previous: bool) {
        let on = self.pad_rumbling(index);
        if on != previous {
            self.rumble[index] = Some(on);
        }
    }

    fn update_input(&mut self, input: &UiInput) {
        let motors: [bool; SLOTS] = std::array::from_fn(|index| self.pad_rumbling(index));
        self.players = input.players;
        self.pointer = input.pointer;
        self.mouse_buttons = input.mouse_buttons;
        self.real_remotes = input.real_remotes;
        self.own_accessories = input.own_accessories;
        self.accessories = input.accessories.clone();
        self.reset = input.reset;
        for (index, was) in motors.into_iter().enumerate() {
            self.update_rumble(index, was);
        }
    }

    fn latch_for_field(
        &mut self,
        field: u64,
        time: u64,
        recorder: Option<&Rc<RefCell<InputRecorder>>>,
    ) {
        if self.latched_field == Some(field) {
            return;
        }
        self.latched_field = Some(field);
        self.latched_controllers = self
            .players
            .map(|player| player.filter(|p| p.has_controller).map(|p| p.controller));
        if let Some(recorder) = recorder {
            let mut rec = recorder.borrow_mut();
            rec.field(field, time);
            for (port, state) in self.latched_controllers.into_iter().enumerate() {
                rec.record_controller(port, field, state);
            }
        }
    }

    fn latch_remotes(
        &mut self,
        field: u64,
        time: u64,
        recorder: Option<&Rc<RefCell<InputRecorder>>>,
    ) {
        if self.latched_remote_field == Some(field) {
            return;
        }
        self.latched_remote_field = Some(field);
        self.latched_accessories = self.accessories.clone();
        self.latched_remotes = std::array::from_fn(|index| {
            if self.own_accessories[index] {
                // Nothing stands in for the real Remote: without it this one is disconnected.
                return self.real_remotes[index].filter(|_| self.accessories[index].is_some());
            }
            self.real_remotes[index].or_else(|| {
                self.players[index]
                    .filter(|player| player.has_remote)
                    .map(|player| {
                        let mut input = remote::Input {
                            buttons: player.remote_buttons,
                            acceleration: player.acceleration,
                            extension: player.extension,
                            ..Default::default()
                        };
                        let point = match player.dsu_pointer {
                            Some(point) => point,
                            None if index == 0 => {
                                input.buttons.0 |= self.mouse_buttons;
                                self.pointer
                            }
                            None => None,
                        };
                        if let Some(calibration) = &self.calibration
                            && (index == 0 || point.is_some())
                        {
                            let mut calibration = calibration.lock().expect("window state lock");
                            if index == 0 {
                                calibration.sample(
                                    point,
                                    time as f64 / f64::from(self.core_hz),
                                    &mut input,
                                );
                            } else {
                                input.pointer = point.and_then(|point| calibration.pointer(point));
                            }
                        } else {
                            input.pointer = point.and_then(remote::Pointer::picture);
                        }
                        input
                    })
            })
        });
        for (input, pulse) in self
            .latched_remotes
            .iter_mut()
            .zip(std::mem::take(&mut self.home_pulses))
        {
            if let Some(input) = input {
                if pulse & home_button::REMOTE != 0 {
                    input.buttons.0 |= remote::Buttons::HOME;
                }
                if pulse & home_button::CLASSIC != 0 {
                    input.extension.classic_buttons |= remote::ClassicButtons::HOME;
                }
            }
        }
        if let Some(recorder) = recorder {
            let mut rec = recorder.borrow_mut();
            rec.field(field, time);
            for (index, plug) in self.pending_extensions.iter_mut().enumerate() {
                if let Some((kind, motion_plus)) = plug.take() {
                    rec.record_extension(index, field, kind);
                    rec.record_motion_plus(index, field, motion_plus);
                }
            }
            for (index, input) in self.latched_remotes.into_iter().enumerate() {
                rec.record_remote(index, field, input);
            }
        }
    }
}

impl Host for DesktopHost {
    fn keep_save(&mut self, title: u64, save: Vec<Change>) -> Result<(), String> {
        super::save_data::keep_for_menu(self.0.borrow().storage.as_deref(), title, save)
    }

    fn radio(&self) -> Option<Arc<dyn crate::hw::Radio>> {
        self.0.borrow().radio.clone()
    }

    fn wii_storage(&mut self) -> Vec<Change> {
        std::mem::take(&mut *self.1.borrow_mut())
    }

    fn audio(&mut self, block: crate::AudioBlock) {
        if let Some(recorder) = &self.3 {
            recorder.borrow_mut().audio(&block);
        }
        if let Some(queue) = &self.2 {
            queue.force_push(block);
        }
    }

    fn present(&mut self, frame: Frame) {
        let mut display = self.0.borrow_mut();
        let wide = display.wide;
        let frame = Arc::new(frame);
        let previous = display
            .previous
            .replace((Arc::clone(&frame), wide))
            .filter(|(previous, previous_wide)| {
                *previous_wide == wide && frame.compatible_field(previous)
            })
            .map(|(previous, _)| previous);
        display.frame = Some(WindowField {
            frame,
            previous,
            wide,
        });
    }

    fn window_aspect(&mut self, wide: bool) {
        self.0.borrow_mut().wide = wide;
    }

    fn yield_requested(&self) -> bool {
        self.0.borrow().frame.is_some()
    }

    fn controller(&mut self, port: usize, frame: u64, time: u64) -> Option<Controller> {
        let mut display = self.0.borrow_mut();
        display.latch_for_field(frame, time, self.3.as_ref());
        if display.calibration.is_none() {
            display.latch_remotes(frame, time, self.3.as_ref());
        }
        *display.latched_controllers.get(port)?
    }

    fn sample_picture_settings(
        &mut self,
        field: u64,
        view: &mut dyn FnMut() -> remote::PictureView,
    ) {
        let display = self.0.borrow();
        if display.latched_remote_field != Some(field)
            && let Some(calibration) = &display.calibration
        {
            calibration
                .lock()
                .expect("window state lock")
                .update(view(), display.real_remotes[0].is_none());
        }
    }

    fn remote(&mut self, index: usize, field: u64, time: u64) -> Option<remote::Input> {
        let mut display = self.0.borrow_mut();
        display.latch_remotes(field, time, self.3.as_ref());
        *display.latched_remotes.get(index)?
    }

    fn remote_extension(&mut self, index: usize, _: u64) -> Option<remote::ExtensionKind> {
        Some(self.0.borrow().plugs.get(index)?.as_ref()?.0)
    }

    fn remote_motion_plus(&mut self, index: usize, _: u64) -> Option<bool> {
        Some(self.0.borrow().plugs.get(index)?.as_ref()?.1)
    }

    fn remote_accessory(&mut self, index: usize) -> Option<remote::Accessory> {
        self.0.borrow().latched_accessories.get(index)?.clone()
    }

    fn mouse_remote_connection(&mut self, connected: bool) {
        if let Some(calibration) = &self.0.borrow().calibration {
            calibration
                .lock()
                .expect("window state lock")
                .connection(connected);
        }
    }

    fn remote_output(&mut self, index: usize, leds: u8, rumble: bool) {
        if index < 4 {
            let mut display = self.0.borrow_mut();
            let previous = display.pad_rumbling(index);
            display.remote_output[index] = Some((leds, rumble));
            display.wii_rumble[index] = rumble;
            if display.remote_uses_pad(index) {
                display.last_rumble_was_remote[index] = true;
            }
            display.update_rumble(index, previous);
        }
    }

    fn switches(&mut self) -> Switches {
        Switches {
            reset_pressed: self.0.borrow().reset,
            ..Switches::default()
        }
    }

    fn log(&mut self, line: &str) {
        self.0.borrow_mut().log.push(line.to_owned());
    }

    fn transport_log(&mut self, line: &str) {
        let mut display = self.0.borrow_mut();
        if let Some(transport) = &mut display.transport {
            if transport.len() == 256 {
                transport.pop_front();
            }
            transport.push_back(line.to_owned());
        }
        if display.log_transport {
            display.log.push(line.to_owned());
        }
    }

    fn rumble(&mut self, channel: usize, mode: u8) {
        let mut display = self.0.borrow_mut();
        if channel < SLOTS {
            let previous = display.pad_rumbling(channel);
            display.gc_rumble[channel] = mode == 1;
            if display.gc_uses_pad(channel) {
                display.last_rumble_was_remote[channel] = false;
            }
            display.update_rumble(channel, previous);
        }
    }
}

fn remote_buttons(buttons: u16) -> remote::Buttons {
    use remote::Buttons;
    let mapping = [
        Buttons::A,
        Buttons::B,
        Buttons::ONE,
        Buttons::TWO,
        Buttons::PLUS,
        Buttons::LEFT,
        Buttons::RIGHT,
        Buttons::DOWN,
        Buttons::UP,
        Buttons::HOME,
        0,
        Buttons::MINUS,
    ];
    remote::Buttons(
        mapping
            .into_iter()
            .enumerate()
            .filter(|(bit, _)| buttons & (1 << bit) != 0)
            .fold(0, |pressed, (_, button)| pressed | button),
    )
}

use alchemii_gui::controls::{
    AXES, BUTTONS, DEFAULT_KEYS, DEFAULT_PAD, DEFAULT_SWING, MOTION_KEYS, MOVEMENT, PAD,
    PAD_EXTRA_DEST, SWING,
};
const RECENTER_KEY: usize = BUTTONS.len() + MOVEMENT.len() + MOTION_KEYS.len() - 1;
// Maps PAD index -> index into a controller sample's values (`pads::PAD_VALUES`).
const PAD_VALUE_INDEX: [usize; 18] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 19];

struct SampledInput {
    bindings_held: [u32; 2],
    controller: Controller,
    remote_buttons: remote::Buttons,
    extension: remote::ExtensionInput,
    shake: bool,
    tilt_left: bool,
    tilt_right: bool,
    gamepad_motion: GamepadMotion,
}

struct Mapping {
    keys: Vec<String>,
    pad: Vec<usize>,
    /// The `swing` and `swing_nunchuk` keys (spec 06 §7.2).
    swing: [String; 2],
}

impl Mapping {
    fn new(
        keyboard: Option<BTreeMap<String, String>>,
        controller: Option<BTreeMap<String, String>>,
    ) -> Result<Self, String> {
        let mut keys = DEFAULT_KEYS.map(str::to_string);
        let mut swing = DEFAULT_SWING.map(str::to_string);
        for (control, key) in keyboard.into_iter().flatten() {
            if let Some(index) = SWING.iter().position(|name| *name == control) {
                swing[index] = key.to_lowercase();
                continue;
            }
            let index = BUTTONS
                .iter()
                .chain(&MOVEMENT)
                .chain(&MOTION_KEYS)
                .position(|name| *name == control)
                .ok_or_else(|| format!("unknown keyboard destination {control:?}"))?;
            keys[index] = key.to_lowercase();
        }
        let keys = keys.into();
        // 0..12 buttons, 12..20 axes, 20 shake (default left_stick = PAD index 17).
        let mut pad: Vec<_> = DEFAULT_PAD.to_vec();
        for (control, source) in controller.into_iter().flatten() {
            let index = BUTTONS
                .iter()
                .chain(&AXES)
                .chain(&PAD_EXTRA_DEST)
                .position(|name| *name == control)
                .ok_or_else(|| format!("unknown controller destination {control:?}"))?;
            pad[index] = PAD
                .iter()
                .position(|name| *name == source)
                .ok_or_else(|| format!("unknown controller input {source:?}"))?;
        }
        Ok(Self { keys, pad, swing })
    }

    /// The swing keys held on `shell`; a key also bound to a control is that control's
    /// (spec 06 §7.2), and the Nunchuk swings only while one is plugged.
    fn swing(&self, shell: &Shell, nunchuk: bool, strength: f64) -> pointer_input::Swing {
        let held = |key: &String| !self.keys.contains(key) && shell.key(key);
        pointer_input::Swing {
            remote: held(&self.swing[0]),
            nunchuk: nunchuk && held(&self.swing[1]),
            strength,
        }
    }

    fn recenter_key(&self, shell: &Shell) -> bool {
        shell.key(&self.keys[RECENTER_KEY])
    }

    /// Samples one player: the keyboard (`keys`, slot 1 only) combined with a controller.
    fn sample(
        &self,
        keys: Option<&Shell>,
        sample: Option<PadSample>,
        gates: Option<(&mut [ButtonGate; 2], bool)>,
    ) -> SampledInput {
        let key = |name: &str| keys.is_some_and(|shell| shell.key(name));
        let pressed = |i: usize| key(&self.keys[i]);
        let values = sample.map_or([0.0; super::pads::PAD_VALUES], |sample| sample.values);
        let pad = |index: usize| values[PAD_VALUE_INDEX[self.pad[index]]];
        let mut key_buttons = 0;
        let mut pad_buttons = 0;
        for i in 0..12 {
            key_buttons |= u16::from(pressed(i)) << i;
            pad_buttons |= u16::from(pad(i) > 0.5) << i;
        }
        let mut state = Controller {
            buttons: key_buttons | pad_buttons,
            ..Controller::default()
        };
        for (i, name) in ["t", "h", "b"].into_iter().enumerate() {
            key_buttons |= u16::from(key(name)) << (12 + i);
            pad_buttons |= u16::from(values[16 + i] > 0.5) << (12 + i);
        }
        let remote_mask = match gates {
            Some(([key_gate, pad_gate], blocked)) => {
                key_gate.allow(key_buttons, blocked) | pad_gate.allow(pad_buttons, blocked)
            }
            None => key_buttons | pad_buttons,
        };
        let axis = |i: usize| {
            let key = i8::from(pressed(12 + 2 * i + 1)) - i8::from(pressed(12 + 2 * i));
            (128.0 + 127.0 * (pad(12 + i) + f32::from(key)).clamp(-1.0, 1.0)).round() as u8
        };
        let analog = |i, key| {
            if pressed(key) {
                255
            } else {
                (255.0 * pad(i).clamp(0.0, 1.0)).round() as u8
            }
        };
        state.stick = [axis(0), axis(1)];
        state.c_stick = [axis(2), axis(3)];
        state.triggers = [analog(16, 11), analog(17, 10)];
        state.analog_buttons = [analog(18, 0), analog(19, 1)];
        let held = |i: usize| remote_mask & (1 << i) != 0;
        let stick = |axes: [u8; 2]| axes.map(|axis| (f32::from(axis) - 128.0) / 127.0);
        let left = stick(state.stick);
        let right = stick(state.c_stick);
        let triggers = state.triggers.map(|axis| f32::from(axis) / 255.0);
        let nunchuk_buttons = u8::from(held(10)) | u8::from(held(11)) << 1;
        use remote::ClassicButtons as Button;
        let classic_buttons = [
            (held(0), Button::A),
            (held(1), Button::B),
            (held(2), Button::X),
            (held(3), Button::Y),
            (held(4), Button::PLUS),
            (held(5), Button::LEFT),
            (held(6), Button::RIGHT),
            (held(7), Button::DOWN),
            (held(8), Button::UP),
            (held(9), Button::ZR),
            (held(10), Button::RIGHT_CLICK),
            (held(11), Button::LEFT_CLICK),
            (held(12), Button::ZL),
            (held(13), Button::MINUS),
            (held(14), Button::HOME),
        ]
        .into_iter()
        .filter(|&(held, _)| held)
        .fold(0, |buttons, (_, bit)| buttons | bit);
        let extension = remote::ExtensionInput {
            stick: left,
            left,
            right,
            triggers,
            nunchuk_buttons,
            classic_buttons,
            rates: [
                right[0] * 440.0,
                (triggers[1] - triggers[0]) * 440.0,
                right[1] * 440.0,
            ],
            ..Default::default()
        };
        let shake = pressed(20) || pad(20) > 0.5;
        let tilt_left = pressed(21);
        let tilt_right = pressed(22);
        let gamepad_motion = sample.map_or(GamepadMotion::default(), |sample| sample.motion);
        let keyboard_motion = (12..RECENTER_KEY).fold(0, |mask, index| {
            mask | (u32::from(pressed(index)) << (index + 3))
        });
        let pad_motion = (12..self.pad.len()).fold(0, |mask, index| {
            mask | (u32::from(pad(index).abs() > 0.5) << (index + 3))
        });
        SampledInput {
            bindings_held: [
                u32::from(key_buttons) | keyboard_motion,
                u32::from(pad_buttons) | pad_motion,
            ],
            controller: state,
            remote_buttons: remote_buttons(remote_mask),
            extension,
            shake,
            tilt_left,
            tilt_right,
            gamepad_motion,
        }
    }
}

/// Where the in-game menu saves an input recording: `Recordings` beside the storage area.
fn recording_path() -> Result<std::path::PathBuf, String> {
    let root = super::default_storage_path()?;
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_secs();
    Ok(root
        .parent()
        .unwrap_or(&root)
        .join("Recordings")
        .join(format!("input-{seconds}.txt")))
}

use super::preferences::read as read_preferences;

fn edit_preferences(
    path: &std::path::Path,
    update: &dyn Fn(&serde_json::Value) -> serde_json::Value,
) -> Result<serde_json::Value, String> {
    super::preferences::edit(path, |settings| {
        let previous = &settings[calibration::STORAGE_KEY];
        let entries = update(previous);
        if &entries != previous
            && !(previous.is_null() && entries.as_array().is_some_and(Vec::is_empty))
        {
            settings[calibration::STORAGE_KEY] = entries.clone();
        }
        entries
    })
}

/// What feeds one player's two ports after the port resolver (spec 06d): the controller and
/// keyboard for its GameCube port and for its Wii Remote. DSU feeds come in the routed
/// [`DsuFrameSample`]; a real Remote replaces the Remote input when it is latched.
#[derive(Clone, Copy, Debug, Default)]
struct PortInputs {
    gc_pad: Option<PadSample>,
    /// The Remote's controller; while DSU drives the Remote only its motion is a fallback.
    remote_pad: Option<PadSample>,
    gc_keys: bool,
    remote_keys: bool,
    /// Something local plays the port (a controller or the keyboard).
    gc_live: bool,
    remote_live: bool,
    /// Both ports have the same controller and keyboard, so one sample serves both.
    shared: bool,
}

impl PortInputs {
    /// Plug-and-play routing with no saved ports: player n's controller plays both of its
    /// ports and the keyboard joins player 1.
    #[cfg(test)]
    fn plain(slot: usize, pad: Option<PadSample>) -> Self {
        let live = slot == 0 || pad.is_some();
        Self {
            gc_pad: pad,
            remote_pad: pad,
            gc_keys: slot == 0,
            remote_keys: slot == 0,
            gc_live: live,
            remote_live: live,
            shared: true,
        }
    }

    /// The inputs the resolver chose for player `slot`; `sample` reads a controller position.
    fn routed(
        resolved: &ports::Resolved,
        slot: usize,
        sample: impl Fn(usize) -> Option<PadSample>,
    ) -> Self {
        let gc = resolved.gamecube[slot];
        let remote = resolved.remote[slot];
        let pad = |feed: &ports::PortFeed| match feed.main {
            Some(ports::Feed::Gamepad(position)) => sample(position),
            _ => None,
        };
        let local = |feed: &ports::PortFeed| {
            feed.keyboard || matches!(feed.main, Some(ports::Feed::Gamepad(_)))
        };
        Self {
            gc_pad: pad(&gc),
            remote_pad: pad(&remote),
            gc_keys: gc.keyboard,
            remote_keys: remote.keyboard,
            gc_live: local(&gc),
            remote_live: local(&remote),
            shared: gc.main == remote.main && gc.keyboard == remote.keyboard,
        }
    }
}

/// Samples one player, applying DSU priority over the routed controller while keeping
/// keyboard OR/stick overrides and calibration button gates (spec 06c §4, 06d §3).
#[allow(clippy::too_many_arguments)]
fn sample_player_slot(
    slot: usize,
    mapping: &Mapping,
    shell: &Shell,
    inputs: PortInputs,
    dsu: &DsuFrameSample,
    motion: &mut MotionProcessor,
    dt: f32,
    gates: Option<(&mut [ButtonGate; 2], bool)>,
    dsu_gates: Option<(&mut [ButtonGate; 3], bool)>,
) -> Option<Player> {
    let dsu_gc = dsu.gamecube[slot];
    let dsu_rem = dsu.remotes[slot];
    let mut dsu_buttons = dsu_rem.map_or((0, 0, 0), |rem| {
        (
            rem.mapped.buttons,
            rem.mapped.nunchuk_buttons,
            rem.mapped.classic_buttons,
        )
    });
    if let Some(([remote, nunchuk, classic], blocked)) = dsu_gates {
        dsu_buttons = (
            remote.allow(dsu_buttons.0, blocked),
            nunchuk.allow(u16::from(dsu_buttons.1), blocked) as u8,
            classic.allow(dsu_buttons.2, blocked),
        );
    }
    let has_controller = inputs.gc_live || dsu_gc.is_some();
    let has_remote = inputs.remote_live || dsu_rem.is_some();
    if !has_controller && !has_remote {
        return None;
    }

    let gc_keys = inputs.gc_keys.then_some(shell);
    let remote_keys = inputs.remote_keys.then_some(shell);
    if dsu_gc.is_none() && dsu_rem.is_none() {
        let (controller, sampled) = if inputs.shared {
            let sampled = mapping.sample(remote_keys, inputs.remote_pad, gates);
            (sampled.controller, sampled)
        } else {
            let controller = mapping.sample(gc_keys, inputs.gc_pad, None).controller;
            (
                controller,
                mapping.sample(remote_keys, inputs.remote_pad, gates),
            )
        };
        let (acceleration, rates) = motion.step(
            dt,
            sampled.gamepad_motion,
            sampled.shake,
            sampled.tilt_left,
            sampled.tilt_right,
            sampled.extension.rates,
        );
        let mut extension = sampled.extension;
        extension.rates = rates;
        return Some(Player {
            controller,
            remote_buttons: sampled.remote_buttons,
            extension,
            acceleration,
            has_controller,
            has_remote,
            dsu_pointer: None,
            dsu_owns_gc: false,
            dsu_owns_remote: false,
        });
    }

    // The Remote's keys and controller for fallback motion, and its buttons when DSU leaves
    // the Remote alone.
    let local = mapping.sample(remote_keys, inputs.remote_pad, None);
    let base = mapping.sample(
        remote_keys,
        if dsu_rem.is_some() {
            None
        } else {
            inputs.remote_pad
        },
        gates,
    );

    let controller = if let Some(gc) = dsu_gc {
        let key_only = mapping.sample(gc_keys, None, None);
        let key_axis = |raw: u8| (f32::from(raw) - 128.0) / 127.0;
        let combine = |dsu_val: f32, key_raw: u8| {
            alchemii_dsu::mapping::axis_to_u8(dsu_val + key_axis(key_raw))
        };
        Controller {
            buttons: key_only.controller.buttons | gc.mapped.buttons,
            stick: [
                combine(gc.mapped.main_stick[0], key_only.controller.stick[0]),
                combine(gc.mapped.main_stick[1], key_only.controller.stick[1]),
            ],
            c_stick: [
                combine(gc.mapped.c_stick[0], key_only.controller.c_stick[0]),
                combine(gc.mapped.c_stick[1], key_only.controller.c_stick[1]),
            ],
            triggers: [
                key_only.controller.triggers[0].max(gc.mapped.triggers[0]),
                key_only.controller.triggers[1].max(gc.mapped.triggers[1]),
            ],
            analog_buttons: [
                key_only.controller.analog_buttons[0].max(gc.mapped.analog_buttons[0]),
                key_only.controller.analog_buttons[1].max(gc.mapped.analog_buttons[1]),
            ],
        }
    } else if inputs.shared {
        local.controller
    } else {
        mapping.sample(gc_keys, inputs.gc_pad, None).controller
    };
    let (remote_buttons, extension, acceleration, dsu_pointer) = if let Some(rem) = dsu_rem {
        let (dsu_btn, dsu_nun, dsu_cls) = dsu_buttons;
        let remote_buttons = remote::Buttons(base.remote_buttons.0 | dsu_btn);
        let add_stick = |a: [f32; 2], b: [f32; 2]| {
            [
                (a[0] + b[0]).clamp(-1.0, 1.0),
                (a[1] + b[1]).clamp(-1.0, 1.0),
            ]
        };
        let extension = remote::ExtensionInput {
            stick: add_stick(rem.mapped.nunchuk_stick, base.extension.stick),
            left: add_stick(rem.mapped.classic_left, base.extension.left),
            right: add_stick(rem.mapped.classic_right, base.extension.right),
            triggers: [
                base.extension.triggers[0].max(rem.mapped.classic_triggers[0]),
                base.extension.triggers[1].max(rem.mapped.classic_triggers[1]),
            ],
            nunchuk_buttons: base.extension.nunchuk_buttons | dsu_nun,
            classic_buttons: base.extension.classic_buttons | dsu_cls,
            // The phone moves the Remote, leaving Nunchuk acceleration at rest.
            acceleration: [0.0, 0.0, 1.0],
            rates: rem.mapped.rates,
        };
        let (fallback_acceleration, _) = motion.step(
            dt,
            local.gamepad_motion,
            local.shake,
            local.tilt_left,
            local.tilt_right,
            [0.0; 3],
        );
        let acceleration = rem.mapped.acceleration.unwrap_or(fallback_acceleration);
        (
            remote_buttons,
            extension,
            acceleration,
            rem.owns_pointer.then_some(rem.pointer),
        )
    } else {
        let (acceleration, rates) = motion.step(
            dt,
            base.gamepad_motion,
            base.shake,
            base.tilt_left,
            base.tilt_right,
            base.extension.rates,
        );
        let mut extension = base.extension;
        extension.rates = rates;
        (base.remote_buttons, extension, acceleration, None)
    };

    Some(Player {
        controller,
        remote_buttons,
        extension,
        acceleration,
        has_controller,
        has_remote,
        dsu_pointer,
        dsu_owns_gc: dsu_gc.is_some(),
        dsu_owns_remote: dsu_rem.is_some(),
    })
}

/// Samples every player with plug-and-play routing (no saved ports): slot 1 from the
/// keyboard and the first controller, slots 2–4 from the controllers there.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn sample_players(
    mapping: &Mapping,
    shell: &Shell,
    pads: [Option<PadSample>; SLOTS],
    dsu: &DsuFrameSample,
    motion: &mut [MotionProcessor; SLOTS],
    dt: f32,
    gates: Option<(&mut [ButtonGate; 2], bool)>,
    dsu_gates: Option<(&mut [ButtonGate; 3], bool)>,
) -> [Option<Player>; SLOTS] {
    let inputs = std::array::from_fn(|slot| PortInputs::plain(slot, pads[slot]));
    sample_routed_players(mapping, shell, inputs, dsu, motion, dt, gates, dsu_gates)
}

/// Samples every player from its routed inputs; the motion mapping of spec 03f section 5
/// runs per player.
#[allow(clippy::too_many_arguments)]
fn sample_routed_players(
    mapping: &Mapping,
    shell: &Shell,
    inputs: [PortInputs; SLOTS],
    dsu: &DsuFrameSample,
    motion: &mut [MotionProcessor; SLOTS],
    dt: f32,
    mut gates: Option<(&mut [ButtonGate; 2], bool)>,
    mut dsu_gates: Option<(&mut [ButtonGate; 3], bool)>,
) -> [Option<Player>; SLOTS] {
    std::array::from_fn(|slot| {
        sample_player_slot(
            slot,
            mapping,
            shell,
            inputs[slot],
            dsu,
            &mut motion[slot],
            dt,
            (slot == 0).then(|| gates.take()).flatten(),
            (slot == 0).then(|| dsu_gates.take()).flatten(),
        )
    })
}

/// The DSU routes the saved servers set up, for the port resolver.
fn dsu_routes(dsu: &DsuManager) -> Vec<ports::DsuRoute> {
    let preferences = dsu.preferences();
    let mut routes = Vec::new();
    for (server, config) in preferences.servers.iter().enumerate().take(4) {
        let active = preferences
            .active_slots
            .get(server)
            .copied()
            .unwrap_or_default();
        for (slot, row) in config.slots.iter().enumerate() {
            let index = usize::from(row.target.player.wrapping_sub(1));
            let target = (active[slot] && index < 4).then(|| match row.target.kind {
                alchemii_dsu::DsuTargetKind::WiiRemote => ports::Port::remote(index),
                alchemii_dsu::DsuTargetKind::GameCube => ports::Port::gamecube(index),
            });
            routes.push(ports::DsuRoute {
                server: server as u8,
                slot: slot as u8,
                target,
                both: row.auto,
                live: target.is_some() && dsu.slot_live(server, slot),
            });
        }
    }
    routes
}

/// The DSU sample each port reads: a port the resolver gave a DSU route reads that route's
/// target; every other port reads nothing from DSU.
fn route_dsu(
    frame: &DsuFrameSample,
    resolved: &ports::Resolved,
    motion_plus: [bool; 4],
) -> DsuFrameSample {
    let source = |feed: &ports::PortFeed, kind| match feed.main {
        Some(ports::Feed::Dsu { target, .. }) if target.kind == kind => Some(target.index),
        _ => None,
    };
    DsuFrameSample {
        gamecube: std::array::from_fn(|port| {
            source(&resolved.gamecube[port], ports::Kind::GameCube)
                .and_then(|index| frame.gamecube[index])
        }),
        remotes: std::array::from_fn(|port| {
            let index = source(&resolved.remote[port], ports::Kind::Remote)?;
            let mut remote = frame.remotes[index]?;
            // The attachment belongs to the destination Remote, even for a reassigned phone.
            if !motion_plus[port] {
                remote.mapped.rates = [0.0; 3];
            }
            Some(remote)
        }),
    }
}

/// The DSU extension each Remote takes (06c §4): an Auto Remote keeps the extension of the
/// DSU row aimed at it even while that row is silent, so a dropout never unplugs it; a
/// Remote set to a DSU slot takes that row's (and the row's own target, if Auto, then
/// doesn't); other Remotes take none.
fn routed_dsu_extensions(
    saved: &ports::Ports,
    configured: [Option<remote::ExtensionKind>; 4],
    routes: &[ports::DsuRoute],
) -> [Option<remote::ExtensionKind>; 4] {
    let claimed = |port: usize| {
        routes.iter().any(|route| {
            route.target_for(ports::Kind::Remote) == Some(ports::Port::remote(port))
                && saved.remote.contains(&ports::Source::Dsu {
                    server: route.server,
                    slot: route.slot,
                })
        })
    };
    std::array::from_fn(|port| match &saved.remote[port] {
        ports::Source::Auto if claimed(port) => None,
        ports::Source::Auto => configured[port],
        ports::Source::Dsu { server, slot } => ports::dsu_route(routes, *server, *slot)
            .and_then(|route| route.target_for(ports::Kind::Remote))
            .and_then(|target| configured[target.index]),
        _ => None,
    })
}

/// Resolves the saved ports against what is connected now (spec 06d §2), routes real
/// Remotes and controller rumble to match, and returns the resolution with the DSU routes.
fn resolve_ports(
    saved: &ports::Ports,
    pads: Option<&mut Pads>,
    real: Option<&mut Box<dyn RealRemotes>>,
    dsu: &DsuManager,
) -> (ports::Resolved, Vec<ports::DsuRoute>) {
    let routes = dsu_routes(dsu);
    let live = ports::Live {
        gamepads: pads.as_deref().map(Pads::devices).unwrap_or_default(),
        keyboard: true,
        real_remotes: real
            .as_deref()
            .map_or([false; 4], |real| real.driver_slots()),
        phones: [false; 4],
        dsu: routes.clone(),
    };
    let resolved = ports::resolve(saved, &live);
    if let Some(real) = real {
        real.route(std::array::from_fn(|port| {
            match resolved.remote[port].main {
                Some(ports::Feed::RealRemote(slot)) => Some(slot),
                _ => None,
            }
        }));
    }
    if let Some(pads) = pads {
        let pad = |feed: &ports::PortFeed| match feed.main {
            Some(ports::Feed::Gamepad(position)) => Some(position),
            _ => None,
        };
        pads.route_rumble(std::array::from_fn(|port| {
            pad(&resolved.remote[port]).or_else(|| pad(&resolved.gamecube[port]))
        }));
    }
    (resolved, routes)
}

/// How often the session publishes its controllers for HOME's Controllers pages.
const CONTROLLERS_EVERY: Duration = Duration::from_millis(250);

/// Each saved DSU server's slots' touch positions.
fn dsu_touch(dsu: &DsuManager) -> Vec<[Option<[u16; 2]>; 4]> {
    (0..dsu.preferences().servers.len())
        .map(|server| std::array::from_fn(|slot| dsu.active_touch_position(server, slot)))
        .collect()
}

/// The controller settings HOME saved, as a running session applies them.
struct ControllerReload {
    ports: ports::Ports,
    mapping: Mapping,
    swing: f64,
    orientation: super::motion::RemoteOrientation,
    dsu: Vec<super::dsu::DsuServerConfig>,
    real_remotes: bool,
    guest_home: bool,
}

/// Reads the controller settings again from `path` (and the DSU servers, which `explicit`,
/// the `--config` file, can override).
fn read_controller_settings(
    path: &std::path::Path,
    explicit: Option<&std::path::Path>,
) -> Result<ControllerReload, String> {
    let config = read_preferences(path)?;
    let map = |key: &str| {
        serde_json::from_value::<std::collections::BTreeMap<String, String>>(config[key].clone())
            .ok()
    };
    let mapping = Mapping::new(map("keyboard"), map("controller"))?;
    let controls = alchemii_gui::controls::Controls::read(&config);
    Ok(ControllerReload {
        ports: controls.ports,
        mapping,
        swing: controls.swing_strength,
        orientation: if controls.remote_orientation == "sideways" {
            super::motion::RemoteOrientation::Sideways
        } else {
            super::motion::RemoteOrientation::Upright
        },
        dsu: super::dsu::load_preferences(explicit)?.servers,
        real_remotes: controls.real_remotes,
        guest_home: controls.guest_home,
    })
}

/// An extension's name on the controller cards.
fn extension_name(kind: remote::ExtensionKind) -> &'static str {
    match kind {
        remote::ExtensionKind::None => "No extension",
        remote::ExtensionKind::Nunchuk => "Nunchuk",
        remote::ExtensionKind::Classic => "Classic Controller",
    }
}

/// Which Remotes have a Classic Controller plugged in.
fn classic(plugged: &[remote::ExtensionKind; 4]) -> [bool; 4] {
    plugged.map(|kind| kind == remote::ExtensionKind::Classic)
}

fn nunchuk_kind(on: bool) -> remote::ExtensionKind {
    if on {
        remote::ExtensionKind::Nunchuk
    } else {
        remote::ExtensionKind::None
    }
}

/// Apply the saved choices once, before the first sample or input recording (spec 06d §3).
/// MotionPlus stays attached for the session, independent of later extension changes.
fn start_remotes(
    remotes: &mut [super::RemoteExtension; 4],
    ports: &ports::Ports,
    remembered: &[players::Remembered; 4],
    wii_play: bool,
) {
    for (index, remote) in remotes.iter_mut().enumerate() {
        remote.motion_plus |= wii_play && ports.motion_plus[index];
        if wii_play && remote.given {
            continue;
        }
        remote.kind = match ports.extension[index] {
            ports::Extension::Game if wii_play => nunchuk_kind(remembered[index].nunchuk),
            ports::Extension::Game => remote.kind,
            ports::Extension::None => remote::ExtensionKind::None,
            ports::Extension::Nunchuk => remote::ExtensionKind::Nunchuk,
            ports::Extension::Classic => remote::ExtensionKind::Classic,
        };
    }
}

/// Which Remotes a real Remote drives, so DSU leaves their pointers alone.
/// Which Remotes use a real one's own accessory: those set to, from when a real Remote plays
/// them. They stay so while it is gone, unless the player picks another source.
fn own_accessories(
    before: [bool; 4],
    saved: &ports::Ports,
    given: [bool; 4],
    resolved: &ports::Resolved,
) -> [bool; 4] {
    let real = real_driven(resolved);
    std::array::from_fn(|port| {
        let returns = matches!(
            saved.remote[port],
            ports::Source::Auto | ports::Source::RealRemote(_)
        );
        (saved.own_accessory[port] || given[port]) && (real[port] || before[port] && returns)
    })
}

/// Which Remotes a real one plays.
fn real_driven(resolved: &ports::Resolved) -> [bool; 4] {
    resolved
        .remote
        .map(|feed| matches!(feed.main, Some(ports::Feed::RealRemote(_))))
}

/// Keeps one player's buttons from the game while a menu is open, and those still held as it
/// closes until they are released. HOME has its own rules ([`home_button`]).
#[derive(Clone, Copy, Default)]
struct MenuGate {
    /// Core, Nunchuk and Classic buttons of the emulated and of the real Remote.
    remotes: [[ButtonGate; 3]; 2],
    controller: ButtonGate,
}

impl MenuGate {
    fn apply(&mut self, player: Option<&mut Player>, real: Option<&mut remote::Input>, open: bool) {
        use alchemii_dsu::mapping::{GC_A, GC_B, GC_L, GC_R};
        let mut none = Player::default();
        let player = player.unwrap_or(&mut none);
        let pad = &mut player.controller;
        let before = pad.buttons;
        pad.buttons = self.controller.allow(before, open);
        let stopped = before & !pad.buttons;
        // The analogue sides of A, B, L and R go with their buttons.
        for (n, bit) in [GC_A, GC_B].into_iter().enumerate() {
            if stopped & bit != 0 {
                pad.analog_buttons[n] = 0;
            }
        }
        for (n, bit) in [GC_L, GC_R].into_iter().enumerate() {
            if stopped & bit != 0 {
                pad.triggers[n] = 0;
            }
        }
        let mut none = remote::Input::default();
        let real = real.unwrap_or(&mut none);
        let [emulated, wireless] = &mut self.remotes;
        for (gates, buttons, extension) in [
            (emulated, &mut player.remote_buttons, &mut player.extension),
            (wireless, &mut real.buttons, &mut real.extension),
        ] {
            let home = buttons.0 & remote::Buttons::HOME;
            buttons.0 = gates[0].allow(buttons.0 & !home, open) | home;
            extension.nunchuk_buttons =
                gates[1].allow(u16::from(extension.nunchuk_buttons), open) as u8;
            let home = extension.classic_buttons & remote::ClassicButtons::HOME;
            extension.classic_buttons =
                gates[2].allow(extension.classic_buttons & !home, open) | home;
        }
    }
}

/// A real accessory's answers are not written to a recording, so it could not be replayed.
const NO_ACCESSORY_RECORDING: &str =
    "Recording is not possible while a Wii Remote uses its own accessories";

/// What the player is told when a recorded session leaves the saved setting off.
const ACCESSORIES_OFF: &str = "The Remote's own accessories are off while recording.";

/// Leaves the saved own accessories off in a session started for recording; whether any were
/// on. Asking for one by option together with a recording is an error.
fn recording_accessories(saved: &mut [bool; 4], given: [bool; 4]) -> Result<bool, String> {
    if given.contains(&true) {
        return Err(NO_ACCESSORY_RECORDING.into());
    }
    Ok(std::mem::take(saved).contains(&true))
}

/// Why a recording ended when the player ended it in HOME.
const STOPPED: &str = "Stopped in HOME";

#[derive(Clone)]
struct UiInput {
    players: [Option<Player>; SLOTS],
    pointer: Option<[f32; 2]>,
    mouse_buttons: u16,
    real_remotes: [Option<remote::Input>; 4],
    real_topology: [Option<(remote::ExtensionKind, bool)>; 4],
    own_accessories: [bool; 4],
    accessories: [Option<remote::Accessory>; 4],
    dsu_extensions: [Option<remote::ExtensionKind>; 4],
    emulated: [Option<remote::ExtensionKind>; 4],
    reset: bool,
    guest_home: bool,
    home_pulses: [u8; SLOTS],
    paused: bool,
    reboot: u64,
    quit: bool,
    return_home: bool,
    save_recording: u64,
    /// Why the recording of this session should end (spec 06e section 9).
    stop_recording: Option<&'static str>,
    /// The last save-state request and its sequence number (spec 06e section 4).
    state_request: (u64, Option<StateRequest>),
    size: [u32; 2],
}

/// A save-state request from HOME.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StateRequest {
    Save(u8),
    Load(u8),
    Fresh,
}

impl UiInput {
    fn remote_topology(
        &self,
        index: usize,
        fallback: super::RemoteExtension,
    ) -> (remote::ExtensionKind, bool) {
        if self.own_accessories[index] {
            // The game does not see the emulated port.
            return (remote::ExtensionKind::None, false);
        }
        self.real_topology[index].unwrap_or((
            self.dsu_extensions[index]
                .or(self.emulated[index])
                .unwrap_or(fallback.kind),
            fallback.motion_plus,
        ))
    }
}

impl Default for UiInput {
    fn default() -> Self {
        Self {
            players: keyboard_only(),
            pointer: None,
            mouse_buttons: 0,
            real_remotes: [None; 4],
            real_topology: [None; 4],
            own_accessories: [false; 4],
            accessories: Default::default(),
            dsu_extensions: [None; 4],
            emulated: [None; 4],
            reset: false,
            guest_home: false,
            home_pulses: [0; SLOTS],
            paused: false,
            reboot: 0,
            quit: false,
            return_home: false,
            save_recording: 0,
            stop_recording: None,
            state_request: (0, None),
            size: [0; 2],
        }
    }
}

#[derive(Default)]
struct UiOutput {
    frame: Option<WindowField>,
    paced_fields: VecDeque<WindowField>,
    display_policy: Option<(super::presentation::Options, u32)>,
    rumble: [Option<bool>; SLOTS],
    remote_output: [Option<(u8, bool)>; 4],
    status: Option<String>,
    speed: Option<Speed>,
    /// Save states are available, with each slot's time (spec 06e section 4).
    slots: Option<Vec<Option<u64>>>,
}

/// Speed figures of spec 06 section 4.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Speed {
    /// Guest seconds per host second.
    speed: f64,
    field_ms: f64,
    audio_ms: f64,
    /// Share of guest instructions run by the fallback executor, 0…1.
    fallback: f64,
}

/// The calibration, whether an attempt needs pictures, and the core clock.
type CalibrationObserver<'a> = (&'a Mutex<Calibration>, &'a AtomicBool, u32);

#[derive(Default)]
pub(super) struct UiBridge {
    input: Mutex<UiInput>,
    changed: Condvar,
    output: Mutex<UiOutput>,
    display_edit: Mutex<Option<(DisplayWidescreen, super::presentation::Options)>>,
    viewport: Arc<Mutex<Option<[f32; 4]>>>,
    guest_cycles: std::sync::atomic::AtomicU64,
    /// Slot times for the shell, taken by the UI thread.
    slots: Mutex<Option<Vec<Option<u64>>>>,
}

impl UiBridge {
    pub(super) fn wake_guest(&self) {
        // Pair with the mutex used by wait_timeout so a device cannot notify
        // between the guest's wait decision and the start of the wait.
        let _input = self.input.lock().expect("window state lock");
        self.changed.notify_one();
    }

    fn present(
        &self,
        screen: Option<&mut Screen>,
        pacing: &mut Option<Pacer<WindowField>>,
        pads: Option<&mut Pads>,
        real: &mut Option<Box<dyn RealRemotes>>,
        guest_status: &mut String,
        overlay_state: (&mut Speed, Option<CalibrationObserver<'_>>),
    ) {
        let (figures, observer) = overlay_state;
        let presented = |field: &WindowField| {
            if let Some((observer, observing, hz)) = observer
                && observing.load(Ordering::Relaxed)
            {
                let mut calibration = observer.lock().expect("window state lock");
                let frame = &field.frame;
                let size = super::capture::observed_size(frame);
                calibration.picture_size(size);
                let time = frame.time as f64 / f64::from(hz);
                if calibration.wants_frame(time)
                    && let Some(rgb) =
                        super::capture::observed_picture(frame, field.previous.as_deref())
                {
                    calibration.observe(time, size, rgb);
                }
            }
        };
        let UiOutput {
            frame,
            paced_fields,
            display_policy,
            rumble,
            remote_output,
            status,
            speed,
            slots,
        } = std::mem::take(&mut *self.output.lock().expect("window state lock"));
        if let Some(slots) = slots {
            self.slots.lock().expect("window state lock").replace(slots);
        }
        if let Some(status) = status {
            *guest_status = status;
        }
        if let Some(speed) = speed {
            *figures = speed;
        }
        if let Some(screen) = screen {
            if let Some((options, core_hz)) = display_policy {
                screen.display_policy(options);
                *pacing = Pacer::new(options.pacing, core_hz);
            }
            if let Some(pacer) = pacing {
                let now = Instant::now();
                if !self.input.lock().expect("window state lock").paused {
                    for field in paced_fields.into_iter().chain(frame) {
                        pacer.push(now, FieldTime::from(field.frame.as_ref()), field);
                    }
                }
                let _ = pacer.submit(now, |field| {
                    Ok::<_, std::convert::Infallible>(
                        screen
                            .present(&field.frame, field.previous.as_deref(), field.wide)
                            .then(|| {
                                presented(field);
                                Instant::now()
                            }),
                    )
                });
            } else if let Some(field) = frame
                && screen.present(&field.frame, field.previous.as_deref(), field.wide)
            {
                presented(&field);
            }
        }
        if let Some(pads) = pads {
            for (slot, on) in rumble.into_iter().enumerate() {
                if let Some(on) = on {
                    pads.rumble(slot, on);
                }
            }
        }
        if let Some(real) = real {
            for (slot, output) in remote_output.into_iter().enumerate() {
                if let Some((leds, rumble)) = output {
                    real.set_guest_output(slot, leds, rumble);
                }
            }
        }
    }
}

struct ReloadedSettings {
    display: super::gpu::WindowOptions,
    volume: f32,
    mute: bool,
    restart: Vec<&'static str>,
}

fn reload_settings(
    context: &super::host::SettingsContext,
    launch: &Arguments,
    launch_display: &display::Resolved,
    using_gpu: bool,
) -> Result<ReloadedSettings, String> {
    let mut preferences = context.display()?;
    let saved = preferences.resolve(&context.capabilities);
    let mut restart = Vec::new();
    for (key, label) in [
        ("renderer", "Renderer"),
        ("texture_pack", "Texture pack"),
        ("texture_dump", "Texture dumping"),
    ] {
        if saved[key].effective != launch_display[key].effective {
            restart.push(label);
        }
    }

    // Resolve live controls for the renderer in use, even if the saved renderer has changed.
    preferences.flags.insert(
        "renderer".into(),
        serde_json::json!(if using_gpu { "gpu" } else { "software" }),
    );
    let mut next = Arguments::default();
    super::preferences::resolve_args(&mut next, &preferences.resolve(&context.capabilities))?;

    if next.presentation.vsync_on() != context.startup_vsync {
        restart.push("VSync");
    }
    let config = read_preferences(&context.config)?;
    if !context.disc_memory_override
        && (config["disc_in_ram"].as_bool().unwrap_or(false) != launch.settings.disc_in_ram
            || config["disc_cache_mib"].as_u64() != launch.settings.disc_cache_mib.map(u64::from))
    {
        restart.push("Memory for game data");
    }
    let volume = context
        .volume_override
        .unwrap_or_else(|| config["volume"].as_f64().unwrap_or(1.0).clamp(0., 1.) as f32);
    let mute = context.mute_override || config["mute"].as_bool().unwrap_or(false);
    Ok(ReloadedSettings {
        display: super::gpu::WindowOptions::from_args(&next),
        volume,
        mute,
        restart,
    })
}

/// Marks the calling thread as user-interactive on macOS, whose timers otherwise allow the
/// default class a wide wake-up leeway: the machine thread's pacing sleeps overshot by about a
/// millisecond, which showed as jitter in every field interval.
fn interactive_thread() {
    #[cfg(target_os = "macos")]
    {
        // `QOS_CLASS_USER_INTERACTIVE` from <sys/qos.h>.
        const USER_INTERACTIVE: u32 = 0x21;
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
        }
        // SAFETY: changes only the calling thread's scheduling class; both arguments are
        // valid values for the call, and a failure leaves the thread as it was.
        let _ = unsafe { pthread_set_qos_class_self_np(USER_INTERACTIVE, 0) };
    }
}

#[derive(Clone, Copy)]
struct PacingAnchor {
    wall: Instant,
    cycle: u64,
}

impl PacingAnchor {
    fn wait(&self, current: Self, next_field: Option<u64>, core_hz: u32) -> Duration {
        let hz = u64::from(core_hz);
        let guest_elapsed = |cycle: u64| {
            let cycles = cycle.saturating_sub(self.cycle);
            Duration::new(cycles / hz, (cycles % hz * 1_000_000_000 / hz) as u32)
        };
        let wall_elapsed = current.wall.duration_since(self.wall);
        let lead = guest_elapsed(current.cycle).saturating_sub(wall_elapsed);
        let field_wait = next_field
            .and_then(|field| guest_elapsed(field).checked_sub(wall_elapsed))
            .filter(|wait| !wait.is_zero());
        lead.min(field_wait.unwrap_or(lead))
            .min(Duration::from_millis(10))
    }

    /// How far host time has run past guest time since the anchor.
    fn behind(&self, current: Self, core_hz: u32) -> Duration {
        let hz = u64::from(core_hz);
        let cycles = current.cycle.saturating_sub(self.cycle);
        let guest = Duration::new(cycles / hz, (cycles % hz * 1_000_000_000 / hz) as u32);
        current.wall.duration_since(self.wall).saturating_sub(guest)
    }
}

/// The machine keeps its pacing origin until it falls this far behind (as the window pacer
/// does, spec 04c §5), so timer overshoot and short stalls are caught up instead of lost.
const MACHINE_REANCHOR: Duration = Duration::from_millis(100);

pub(super) struct WindowExit {
    pub title: Option<u64>,
}

pub(super) fn run<G: Guest>(
    disc: &mut Disc,
    config: Config,
    guest: &G,
    hardware: HardwareConfig,
    rom: Vec<u8>,
    mut args: Arguments,
) -> Result<WindowExit, String> {
    if args.script.is_some()
        || args.result.is_some()
        || args.audio.is_some()
        || args.audio_wav.is_some()
        || args.png.is_some()
        || args.frame_hashes
        || args.no_frame_pixels
        || args.guest_result
    {
        return Err("capture, input scripts and test exits require a headless build".into());
    }
    if args.frames == Some(0) {
        return Ok(WindowExit { title: None });
    }
    // The session loop ends the game when the system asks, with everything kept.
    super::ending::claim();
    let (context, display_values) =
        startup_display(disc, &mut args, config.profile == crate::Profile::Wii)?;

    #[cfg(target_os = "macos")]
    let _activity = super::macos_bt::GameActivity::begin();
    let Some(host) = super::host::installed() else {
        return run_session(
            disc,
            config,
            guest,
            hardware,
            rom,
            args,
            &display_values,
            None,
        );
    };
    // A shell owns the window (docs/rune-gui-rust.md): it takes the main thread, and the
    // loop below runs on a session thread, pumping the shell's input instead of winit's.
    let link = Arc::new(HostLink::new(super::title_name(disc)));
    link.set_settings_context(context);
    thread::scope(|scope| {
        let session = thread::Builder::new()
            .name("alchemii session".into())
            .spawn_scoped(scope, || {
                let outcome = run_session(
                    disc,
                    config,
                    guest,
                    hardware,
                    rom,
                    args,
                    &display_values,
                    Some(link.clone()),
                );
                if let Err(error) = &outcome {
                    link.event(HostEvent::Status(error.clone()));
                }
                super::trace_handoff("session ended");
                link.stop();
                outcome
            })
            .map_err(|error| format!("session thread: {error}"))?;
        // Wake the scoped session even if the display backend unwinds on
        // the main thread. The session then drops its hardware normally.
        let shown =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| host.run(link.clone())));
        link.update(|input| input.closed = true);
        link.command(HostCommand::Quit);
        let outcome = session
            .join()
            .map_err(|_| "desktop session thread panicked".to_string())?;
        match shown {
            Ok(result) => result.and(outcome),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

fn startup_display(
    disc: &Disc,
    args: &mut Arguments,
    is_wii: bool,
) -> Result<(super::host::SettingsContext, display::Resolved), String> {
    let legacy = args.default_config_path.clone().map_or_else(
        || super::default_storage_path().map(|root| root.join("config.json")),
        Ok,
    )?;
    let mut context = super::host::SettingsContext {
        user: super::paths::settings()?,
        config: args.config_path.clone().unwrap_or_else(|| legacy.clone()),
        explicit_config: args.config_path.clone(),
        legacy,
        identity: super::preferences::identity(disc),
        flags: args.display_flags.clone(),
        capabilities: super::gpu::probe_display()?,
        storage: args
            .storage
            .clone()
            .map_or_else(super::default_storage_path, Ok)?,
        volume_override: args.volume_override,
        mute_override: args.mute_override,
        disc_memory_override: args.disc_memory_override,
        startup_vsync: true,
        is_wii,
    };
    let display_preferences = context.display()?;
    let display_values = display_preferences.resolve(&context.capabilities);
    for (key, option) in &display_values {
        if let Some(reason) = option.reason {
            if option.source == display::Source::Flag
                && matches!(
                    *key,
                    "renderer" | "scale" | "display_widescreen" | "texture_pack" | "texture_dump"
                )
            {
                return Err(format!("--{}: {reason}", key.replace('_', "-")));
            }
            eprintln!("display: {key}: {reason}");
        }
    }
    if display_values["renderer"].effective == "software"
        && (args.exact_copies
            || ["msaa", "anisotropy", "scale"].into_iter().any(|key| {
                display_preferences
                    .flags
                    .get(key)
                    .and_then(serde_json::Value::as_u64)
                    .is_some_and(|level| level > 1)
            }))
    {
        return Err("The supplied graphics options require the GPU renderer.".into());
    }
    super::preferences::resolve_args(args, &display_values)?;
    context.startup_vsync = args.presentation.vsync_on();
    eprintln!(
        "display: run renderer {}, scale {}",
        display_values["renderer"]
            .effective
            .as_str()
            .unwrap_or("software"),
        args.scale.unwrap_or(1)
    );
    Ok((context, display_values))
}

#[allow(clippy::too_many_arguments)]
fn run_session<G: Guest>(
    disc: &mut Disc,
    config: Config,
    guest: &G,
    hardware: HardwareConfig,
    rom: Vec<u8>,
    args: Arguments,
    display_values: &display::Resolved,
    link: Option<Arc<HostLink>>,
) -> Result<WindowExit, String> {
    let preference_path = super::paths::settings();
    let identity = calibration::Identity::from_disc(disc);
    let preferences = identity.map(|identity| {
        let entries = preference_path
            .as_ref()
            .ok()
            .and_then(|path| read_preferences(path).ok())
            .map(|settings| settings[calibration::STORAGE_KEY].clone())
            .unwrap_or_default();
        Arc::new(Mutex::new(Calibration::new(Some(identity), entries)))
    });
    let mut args = args;
    if args.play_record.is_some() {
        // A game can read its picture back, and a headless replay draws without these.
        args.msaa = None;
        args.anisotropy = None;
    }
    let is_wii = config.profile == crate::Profile::Wii;
    let started_guest_home = is_wii && args.settings.home_button.as_deref() == Some("game");

    // Which source plays each port (spec 06d). Controllers keep the position they connect
    // in; the resolver routes them, and an older `controller_slots` list reads as ports.
    let mut saved_ports = ports::Ports::read(&serde_json::json!({
        ports::STORAGE_KEY: args.settings.controller_ports.take(),
        "controller_slots": args.settings.controller_slots.take(),
    }));
    let given_accessories = args.remote_extensions.map(|remote| remote.own_accessory);
    let recording = args.play_record.is_some() || args.record_input.is_some();
    let radio: Option<Arc<dyn crate::hw::Radio>> = None;
    #[cfg(target_os = "linux")]
    let radio = if is_wii && let Some(id) = std::env::var_os("ALCHEMII_WII_USB") {
        if recording {
            return Err("USB Bluetooth cannot record replay input".into());
        }
        let id = id.to_str().ok_or("ALCHEMII_WII_USB requires VID:PID")?;
        Some(super::usb_radio::open(id)?)
    } else {
        radio
    };
    if let Some(link) = &link
        && radio.is_some()
    {
        link.set_abilities(super::host::Abilities {
            usb_sync: true,
            save_states: false,
        });
    }
    let accessories_off =
        recording && recording_accessories(&mut saved_ports.own_accessory, given_accessories)?;
    let mut own = [false; 4];
    // What this game's players had plugged in last time; without a launch option or a port's
    // own choice, a Remote starts as they left it and gets its Nunchuk once that is used
    // (spec 06d §3). Exact mode keeps the launch options' extensions.
    let game = disc.identity.identifier.clone();
    let mut remembered = preference_path
        .as_ref()
        .map_or_else(|_| Default::default(), |path| players::load(path, &game));
    let wii_play = is_wii && args.fast.play;
    let given = args.remote_extensions.map(|remote| remote.given);
    let given_motion_plus = args.remote_extensions.map(|remote| remote.motion_plus);
    let automatic = move |ports: &ports::Ports, index: usize| {
        wii_play && !given[index] && ports.extension[index] == ports::Extension::Game
    };
    let mut nunchuk_watch = [players::AutoNunchuk::default(); 4];
    start_remotes(
        &mut args.remote_extensions,
        &saved_ports,
        &remembered,
        wii_play,
    );
    let auto_enabled = preferences.is_some() && args.fast.play;
    let mut mapping = Mapping::new(
        args.settings.keyboard.take(),
        args.settings.controller.take(),
    )?;
    let mut orientation = args.settings.remote_orientation;
    let mut motion = [MotionProcessor::new(orientation); SLOTS];
    let mut swing_strength = args.settings.swing_strength.unwrap_or(1.0);
    let mut nunchuk_plugged =
        args.remote_extensions[0].kind == alchemii_wii::remote::ExtensionKind::Nunchuk;
    let mut event_loop = if link.is_none() {
        Some(EventLoop::new().map_err(|error| format!("window system: {error}"))?)
    } else {
        None
    };
    let mut shell = Shell {
        center: args.window_center,
        host: link.clone(),
        ..Shell::default()
    };
    let opened = Instant::now();
    if let Some(event_loop) = &mut event_loop {
        while shell.window.is_none() && shell.error.is_none() {
            if let PumpStatus::Exit(_) =
                event_loop.pump_app_events(Some(Duration::from_millis(10)), &mut shell)
            {
                break;
            }
            if opened.elapsed() > Duration::from_secs(10) {
                break;
            }
        }
    } else {
        // The host reports its game area once its window is up. Its first start can compile
        // every pipeline (about 30 s on a Raspberry Pi 5 with a cold Mesa cache).
        while shell.host_size[0] == 0 && !shell.closed && opened.elapsed() < Duration::from_secs(90)
        {
            shell.pump_host(Duration::from_millis(10));
        }
        if shell.host_size[0] == 0 {
            return Err("the window shell did not open its window".into());
        }
    }
    if let Some(error) = shell.error.take() {
        return Err(error);
    }
    let window = shell.window.clone();
    if window.is_none() && link.is_none() {
        return Err("could not open desktop window".into());
    }
    let mut pads = match Pads::open(Vec::new()) {
        Ok(pads) => Some(pads),
        Err(error) => {
            eprintln!("game controllers unavailable: {error}");
            None
        }
    };
    let mut dsu = DsuManager::load(args.config_path.as_deref()).unwrap_or_else(|error| {
        eprintln!("DSU: {error}");
        DsuManager::new(Default::default())
    });
    for diagnostic in &dsu.preferences().diagnostics {
        let server = diagnostic.server + 1;
        let message = &diagnostic.message;
        if let Some(slot) = diagnostic.slot {
            eprintln!("DSU server {server}, slot {}: {message}", slot + 1);
        } else {
            eprintln!("DSU server {server}: {message}");
        }
    }
    // Where HOME's Controllers pages read and save the controller settings.
    let controls_path = args
        .config_path
        .clone()
        .or_else(|| args.default_config_path.clone())
        .or_else(|| {
            super::default_storage_path()
                .ok()
                .map(|root| root.join("config.json"))
        });
    let explicit_config = args.config_path.clone();
    // The extensions the session started with, which a port's "game" choice goes back to.
    let started_extensions = args.remote_extensions.map(|remote| remote.kind);
    let motion_plus = args.remote_extensions.map(|remote| remote.motion_plus);
    let mut plugged = started_extensions;
    dsu.poses = remembered.map(|player| player.pose);
    let started_real_remotes = args.settings.real_remotes;
    let mut controllers_published: Option<Instant> = None;
    let bridge = Arc::new(UiBridge::default());
    let mut real = if radio.is_none() && args.settings.real_remotes {
        match remotes::start() {
            Ok(real) => Some(Box::new(remotes::Routed::new(real)) as Box<dyn RealRemotes>),
            Err(error) => {
                eprintln!("{error}");
                None
            }
        }
    } else {
        None
    };
    let (observations, gpu_observer) = if auto_enabled && let Some(calibration) = &preferences {
        let (output, receiver) = std::sync::mpsc::sync_channel(1);
        (
            Some(receiver),
            Some(super::gpu::Observer::new(
                calibration.clone(),
                output,
                config.core_hz,
            )),
        )
    } else {
        (None, None)
    };
    let mut gpu = None;
    let mut screen = None;
    // The size the picture starts with. The window may have another one before the guest thread
    // runs, which must then count as a change.
    let first_size = shell.size();
    if args.gpu != Some(false) {
        // When the GPU renderer cannot start, the software renderer's fields are presented
        // through the back end (spec 09 section 3).
        let worker = match (&window, &link) {
            (Some(window), _) => super::gpu::Worker::window(
                window.clone(),
                first_size,
                &args,
                config.core_hz,
                Arc::clone(&bridge.viewport),
                gpu_observer,
            ),
            (None, Some(link)) => super::gpu::Worker::hosted(
                link.clone(),
                first_size,
                &args,
                config.core_hz,
                Arc::clone(&bridge.viewport),
                gpu_observer,
            ),
            (None, None) => Err("no window".into()),
        };
        match worker {
            Ok(worker) => gpu = Some(worker),
            // Without its back end the window does not open at all.
            Err(error) if super::gpu::is_back_end_error(&error) => return Err(error),
            Err(error) => {
                eprintln!("GPU renderer unavailable ({error}); using the software renderer")
            }
        }
    }
    if gpu.is_none() {
        screen = Some(match (&window, &link) {
            (Some(window), _) => {
                Screen::new(window.clone(), first_size, args.presentation, args.filter)?
            }
            (_, Some(link)) => {
                Screen::hosted(link.clone(), first_size, args.presentation, args.filter)?
            }
            _ => return Err("no window".into()),
        });
    }
    let mut window_pacer = Pacer::new(args.presentation.pacing, config.core_hz);
    let overlay = gpu.as_ref().map(super::gpu::Worker::overlay);
    let mut live_display = super::gpu::WindowOptions::from_args(&args);
    let output = if args.audio_output.disabled {
        None
    } else {
        match super::audio::device::open(
            args.audio_output,
            &bridge,
            args.stats || args.report.is_some(),
        ) {
            Ok(output) => Some(output),
            Err(error) => {
                eprintln!("audio output unavailable: {error}. Continuing silently.");
                None
            }
        }
    };
    let audio_queue = output.as_ref().map(|output| output.queue.clone());
    let live_sound = output.as_ref().map(|output| output.sound.clone());
    if let Some(link) = &link
        && config.profile == crate::Profile::Wii
    {
        link.set_motion(super::host::MotionSettings {
            extensions: args.remote_extensions.map(|remote| match remote.kind {
                remote::ExtensionKind::None => Some(false),
                remote::ExtensionKind::Nunchuk => Some(true),
                _ => None,
            }),
            strength: (swing_strength * 10.).round() as u8,
        });
    }
    let audio_underruns = output.as_ref().and_then(|output| output.underruns.clone());
    let storage_root = args
        .storage
        .clone()
        .map_or_else(super::paths::wii_storage, Ok)?;
    let storage_path = (config.profile == crate::Profile::Wii).then_some(&storage_root);
    let default_card = if args.card_paths[0].is_none() {
        Some(super::default_card_path(args.storage.as_deref())?)
    } else {
        None
    };
    let started = Instant::now();
    {
        if let Some(pads) = &mut pads {
            pads.poll();
        }
        let (resolved, routes) = resolve_ports(&saved_ports, pads.as_mut(), real.as_mut(), &dsu);
        let frame = route_dsu(
            &dsu.sample_with_real_remotes(real_driven(&resolved), classic(&plugged)),
            &resolved,
            motion_plus,
        );
        let inputs = std::array::from_fn(|slot| {
            PortInputs::routed(&resolved, slot, |position| {
                pads.as_ref().and_then(|pads| pads.sample(position))
            })
        });
        let mut players = sample_routed_players(
            &mapping,
            &shell,
            inputs,
            &frame,
            &mut motion,
            0.0,
            None,
            None,
        );
        let input = &mut *bridge.input.lock().expect("window state lock");
        if link.is_some() {
            home_button::clear_initial_input(&mut players, is_wii);
            input.guest_home = started_guest_home;
        }
        input.players = players;
        input.dsu_extensions =
            routed_dsu_extensions(&saved_ports, dsu.configured_remote_extensions(), &routes);
        input.pointer = shell.pointer(false);
        input.reset = shell.key("r");
        input.size = shell.size();
    }
    if auto_enabled && let Some(state) = &preferences {
        state.lock().expect("window state lock").enable_auto(true);
    }
    let observer = preferences
        .as_deref()
        .filter(|_| auto_enabled)
        .map(|state| {
            let observing = state.lock().expect("window state lock").observing();
            (state, observing, config.core_hz)
        });
    // Every stdout line of the run, from both threads, in call order and off the guest thread.
    let mut lines = super::lines::Lines::stdout();
    let run_guest = |bridge: &UiBridge| -> Result<Option<u64>, String> {
        interactive_thread();
        let using_gpu = gpu.is_some();
        let recorder = if !using_gpu {
            args.record
                .as_deref()
                .map(super::recording::Recorder::new)
                .transpose()?
        } else {
            None
        };
        let _storage_lock = StorageArea::lock_session(&storage_root).inspect_err(|error| {
            if error == super::storage::IN_USE {
                super::ending::trouble(super::ending::Cause::StorageInUse, error);
            }
        })?;
        let (mut play_record, mut recording) = match &args.play_record {
            Some(request) => {
                let run = super::play_record::Run {
                    config: &config,
                    hardware: &hardware,
                    storage: storage_path.map(std::path::PathBuf::as_path),
                    default_card: default_card.as_deref(),
                    gpu: using_gpu,
                };
                let (record, input) = super::play_record::PlayRecord::start(request, &args, &run)?;
                (Some(record), input)
            }
            // Always kept, so the in-game menu can save what the guest has received.
            None => (
                None,
                args.record_input
                    .clone()
                    .map_or_else(InputRecorder::in_memory, InputRecorder::new),
            ),
        };
        recording.boot_remotes(args.remote_extensions);
        let input_recorder = Some(Rc::new(RefCell::new(recording)));
        let host = DesktopHost(
            Rc::new(RefCell::new(Display {
                storage: storage_path.cloned(),
                radio: radio.clone(),
                transport: args.report.as_ref().map(|_| VecDeque::new()),
                calibration: preferences.clone(),
                core_hz: config.core_hz,
                log_transport: args.stats,
                ..Display::default()
            })),
            Default::default(),
            audio_queue.clone(),
            input_recorder.clone(),
        );
        let machine_settings = args.settings.machine()?;
        let mut cards = super::cards::Cards::new(&args, default_card);
        let mut area = None;
        let start = |disc: &mut Disc, area: &mut Option<StorageArea>| {
            if let Some(root) = storage_path {
                let (backend, entries) = StorageArea::load_for(root, super::disc_title(disc))?;
                *area = Some(backend);
                *host.1.borrow_mut() = entries;
            }
            let mut machine = guest.boot(
                disc,
                Box::new(host.clone()),
                &BootRequest {
                    config,
                    hardware: hardware.clone(),
                    rom: &rom,
                    settings: &machine_settings,
                    launched: args.launched,
                },
            )?;
            for (index, extension) in args.remote_extensions.iter().enumerate() {
                machine.plug_remote_extension(index, extension.kind, extension.motion_plus);
            }
            persist(area, &mut machine, false)?;
            machine.force_fallback(args.fallback);
            if args.fast.dsp {
                machine.attach_fast_dsp(args.fast.dsp_quantum_ms)?;
            }
            if args.report.is_some() {
                machine.enable_report(args.collect_report_samples());
            }
            if let Some(gpu) = &gpu {
                machine.attach_gpu(gpu)?;
            }
            if let Some(recorder) = &recorder {
                machine
                    .native()
                    .ok_or("stream recordings need a native build")?
                    .set_render_sink(crate::RenderMode::Mirror, recorder.clone());
            }
            machine.set_display_aspect_detection(args.display_widescreen != DisplayWidescreen::Off);
            Ok::<_, String>(machine)
        };
        let mut machine = start(disc, &mut area)?;
        cards.attach(&mut machine, None::<&mut G::Machine>)?;
        // Save states (spec 06e): under the storage root, for a machine that has them.
        let store = args
            .game
            .clone()
            .filter(|_| radio.is_none() && machine.has_save_states())
            .and_then(|game| {
                let root = args
                    .storage
                    .clone()
                    .map_or_else(super::default_storage_path, Ok)
                    .ok()?;
                let host = if machine.native().is_some() {
                    "native"
                } else {
                    "wasm"
                };
                Some(super::states::Store::new(&root, game, host))
            });
        let status = |text: String| {
            bridge.output.lock().expect("window state lock").status = Some(text);
        };
        let show_recording = |seconds| {
            if let Some(link) = &link {
                link.set_recording(seconds);
            }
        };
        show_recording(play_record.as_ref().map(|_| 0));
        // The shell need not wait for what is still to be written.
        let leaving = |title| {
            if let Some(link) = &link {
                link.leave(title);
            }
        };
        let end_recording = |record: &mut Option<super::play_record::PlayRecord>, reason: &str| {
            let (Some(record), Some(input)) = (record.take(), &input_recorder) else {
                return Ok(());
            };
            show_recording(None);
            let outcome = record.end(input, reason);
            status(match &outcome {
                Ok(()) if reason == STOPPED => "Recording saved.".into(),
                Ok(()) => format!("Recording saved. {reason}."),
                Err(error) => format!("The recording stopped: {error}"),
            });
            outcome
        };
        let publish_slots = |store: &super::states::Store| {
            let slots = store.list();
            bridge.output.lock().expect("window state lock").slots = Some(slots.clone());
            slots
        };
        if let (Some(link), Some(store)) = (&link, &store) {
            link.pictures.open(store.directory().to_owned());
        }
        // Set when the machine must boot again (a failed resume or Start fresh).
        let mut restart = false;
        // The guest's memory is from a resume state.
        let mut resumed = false;
        if let Some(store) = &store {
            publish_slots(store);
            let taken = if args.resume_kept {
                store.resume_kept(&mut machine)
            } else if args.resume {
                store.resume(&mut machine)
            } else {
                None
            };
            if let Some(taken) = taken {
                if let Some(gpu) = &gpu {
                    gpu.reset()?;
                }
                match taken {
                    Ok(()) => {
                        cards.loaded_state(&mut machine)?;
                        resumed = true;
                        status("Resumed where you left off.".into());
                    }
                    Err(super::states::Refused { reason, kept }) => {
                        eprintln!("resume state: {reason}");
                        status(if kept {
                            super::states::STARTED_FRESH.into()
                        } else {
                            "Couldn't resume, so the game started fresh.".into()
                        });
                        restart = true;
                    }
                }
            }
        }
        let mut state_requests = 0;
        // A slot save waiting for the end of the current field, and the slices run since.
        let mut pending_save: Option<(u8, u32)> = None;
        let mut presentation_mode = args.presentation.pacing;
        let mut aspect = args.display_widescreen;
        let mut software_policy = None;
        let mut pacing = None;
        let mut next_field = None;
        let mut needs_pacing = false;
        let mut last_wait: Option<WaitTimeoutResult> = None;
        let boot_topology = args
            .remote_extensions
            .map(|r| Some((r.kind, r.motion_plus)));
        // Auto-resume replaced the plugs set at boot with the previous session's.
        // Reconcile once with the first live sample, including real Remote overrides.
        let mut applied_topology = if resumed && wii_play {
            [None; 4]
        } else {
            boot_topology
        };
        let mut fields: usize = 0;
        let mut saved_recordings = 0;
        let mut figures = (Instant::now(), 0u64, 0usize, 0u64, 0u64);
        let mut sample_input = true;
        let mut gpu_flushed_for_pause = false;
        let mut reboot = 0;
        let mut size = first_size;
        // Since the last start of the game, a real accessory was in use.
        let mut accessory_used = false;
        let waits = crate::waits::Statistics::start(args.stats);

        let outcome = (|| {
            loop {
                let mut control = bridge.input.lock().expect("window state lock");
                let input = control.clone();
                if let Some(reason) = input.stop_recording
                    && play_record.is_some()
                {
                    drop(control);
                    let _ = end_recording(&mut play_record, reason);
                    continue;
                }
                if input.return_home || input.quit {
                    drop(control);
                    super::trace_handoff("guest stopped");
                    if input.return_home {
                        leaving(super::HOME_TITLE);
                    }
                    // Leaving the game keeps where it was (spec 06e section 5), once the saves it
                    // relies on are stored.
                    if args.resume_on_quit
                        && let Some(store) = &store
                        && let Err(error) = persist(&mut area, &mut machine, true)
                            .and_then(|()| cards.persist(&mut machine, true))
                            .and_then(|()| {
                                store.save(
                                    super::states::Which::Resume,
                                    fields as u64,
                                    &[],
                                    &mut machine,
                                )
                            })
                    {
                        eprintln!("resume state: {error}");
                    }
                    return Ok(input.return_home.then_some(super::HOME_TITLE));
                }
                if input.state_request.0 != state_requests {
                    state_requests = input.state_request.0;
                    drop(control);
                    let Some(store) = &store else {
                        status("Save states are not available in this game.".into());
                        continue;
                    };
                    match input.state_request.1 {
                        Some(StateRequest::Save(slot)) => pending_save = Some((slot, 0)),
                        Some(StateRequest::Load(slot)) => {
                            let path = store.path(super::states::Which::Slot(slot));
                            if !path.exists() {
                                status(format!("Slot {slot} is empty."));
                                continue;
                            }
                            let _ = end_recording(&mut play_record, "A saved place was loaded");
                            if let Some(gpu) = &gpu {
                                gpu.reset()?;
                            }
                            persist(&mut area, &mut machine, true)?;
                            cards.persist(&mut machine, true)?;
                            let which = super::states::Which::Slot(slot);
                            let loaded = store
                                .load(which, &mut machine)
                                .and_then(|_| cards.loaded_state(&mut machine));
                            match loaded {
                                Ok(()) => {
                                    resumed = false;
                                    status(format!("Loaded slot {slot}."));
                                    pacing = None;
                                    next_field = None;
                                    sample_input = true;
                                }
                                Err(error) => {
                                    status(format!("Couldn't load slot {slot}: {error}"));
                                }
                            }
                        }
                        Some(StateRequest::Fresh) => {
                            let _ = std::fs::remove_file(store.path(super::states::Which::Resume));
                            restart = true;
                        }
                        None => {}
                    }
                    continue;
                }
                let resize = size != input.size;
                if resize || input.reboot != reboot || restart {
                    drop(control);
                    if resize {
                        size = input.size;
                        if let Some(gpu) = &gpu {
                            gpu.resize(size);
                        }
                    }
                    if input.reboot == reboot && !restart {
                        continue;
                    }
                    restart = false;
                    resumed = false;
                    accessory_used = false;
                    reboot = input.reboot;
                    let _ = end_recording(&mut play_record, "The game started again");
                    if let Some((observer, ..)) = &observer {
                        observer
                            .lock()
                            .expect("window state lock")
                            .invalidate_auto();
                    }
                    persist(&mut area, &mut machine, true)?;
                    cards.persist(&mut machine, true)?;
                    if let Some(gpu) = &gpu {
                        gpu.reset()?;
                    }
                    if let Some(recorder) = &recorder {
                        recorder.reset();
                    }
                    if let Some(input_recorder) = &input_recorder {
                        let mut recording = input_recorder.borrow_mut();
                        recording.reset();
                        recording.boot_remotes(args.remote_extensions);
                    }
                    let mut restarted = start(disc, &mut area)?;
                    cards.attach(&mut restarted, Some(&mut machine))?;
                    machine = restarted;
                    applied_topology = boot_topology;
                    *host.0.borrow_mut() = Display {
                        radio: radio.clone(),
                        transport: args.report.as_ref().map(|_| VecDeque::new()),
                        calibration: preferences.clone(),
                        core_hz: config.core_hz,
                        log_transport: args.stats,
                        ..Display::default()
                    };
                    *bridge.output.lock().expect("window state lock") = UiOutput {
                        frame: None,
                        paced_fields: VecDeque::new(),
                        rumble: [Some(false); SLOTS],
                        remote_output: [Some((0, false)); 4],
                        status: None,
                        speed: None,
                        display_policy: None,
                        slots: None,
                    };
                    pacing = None;
                    next_field = None;
                    sample_input = true;
                    continue;
                }
                if input.save_recording != saved_recordings {
                    drop(control);
                    saved_recordings = input.save_recording;
                    let status = match (&input_recorder, recording_path()) {
                        _ if accessory_used => NO_ACCESSORY_RECORDING.into(),
                        (Some(recorder), Ok(path)) => match recorder.borrow().write_to(&path) {
                            Ok(()) => format!("Input recording saved to {}", path.display()),
                            Err(error) => error,
                        },
                        (_, Err(error)) => error,
                        (None, _) => "No input recording".into(),
                    };
                    bridge.output.lock().expect("window state lock").status = Some(status);
                    continue;
                }
                // A slot save runs the paused guest on to the end of its field.
                if input.paused && pending_save.is_none() {
                    if let Some(gpu) = &gpu
                        && !gpu_flushed_for_pause
                    {
                        drop(control);
                        pause_log("guest pausing: flushing the GPU");
                        gpu.pause_presentation(presentation_mode);
                        gpu.finished_frames(0)?;
                        pause_log("guest paused: GPU flushed");
                        gpu_flushed_for_pause = true;
                        continue;
                    }
                    pacing = None;
                    next_field = None;
                    sample_input = true;
                    host.0.borrow_mut().home_pulses = [0; SLOTS];
                    drop(bridge.changed.wait(control).expect("window state lock"));
                    continue;
                }
                if gpu_flushed_for_pause {
                    pause_log("guest resumed");
                }
                gpu_flushed_for_pause = false;
                let previous_wait = last_wait.take();
                if needs_pacing || pacing.is_none() {
                    let current = PacingAnchor {
                        wall: Instant::now(),
                        cycle: machine.time(),
                    };
                    let anchor = pacing.get_or_insert(current);
                    if needs_pacing {
                        let wait = anchor.wait(current, next_field, config.core_hz);
                        needs_pacing = !wait.is_zero();
                        // An early notification allows one guest slice to service the device.
                        if needs_pacing && previous_wait.is_none_or(|wait| wait.timed_out()) {
                            let (control, timeout) = bridge
                                .changed
                                .wait_timeout(control, wait)
                                .expect("window state lock");
                            drop(control);
                            last_wait = Some(timeout);
                            continue;
                        }
                        // Keep the anchor through timer overshoot and short stalls, which
                        // the next slices catch up; a deficit dropped at every late check
                        // added up to over a millisecond per field on macOS.
                        if !needs_pacing
                            && anchor.behind(current, config.core_hz) > MACHINE_REANCHOR
                        {
                            *anchor = current;
                        }
                    }
                }
                let home_pulses = if sample_input && !input.paused {
                    std::mem::take(&mut control.home_pulses)
                } else {
                    [0; SLOTS]
                };
                drop(control);
                if let Some((next_aspect, timing)) = bridge
                    .display_edit
                    .lock()
                    .expect("window state lock")
                    .take()
                {
                    aspect = next_aspect;
                    machine.set_display_aspect_detection(aspect != DisplayWidescreen::Off);
                    if aspect == DisplayWidescreen::Off {
                        host.0.borrow_mut().wide = false;
                    }
                    presentation_mode = timing.pacing;
                    if let Some(gpu) = &gpu {
                        gpu.commit_display()?;
                    } else {
                        software_policy = Some(timing);
                    }
                }
                if sample_input {
                    if input.reset {
                        let _ = end_recording(&mut play_record, "Reset was pressed");
                    }
                    let mut display = host.0.borrow_mut();
                    for (index, applied) in applied_topology.iter_mut().enumerate() {
                        let desired = input.remote_topology(index, args.remote_extensions[index]);
                        if Some(desired) != *applied {
                            *applied = Some(desired);
                            if args.play_record.is_some() {
                                display.plugs[index] = Some(desired);
                            } else {
                                machine.plug_remote_extension(index, desired.0, desired.1);
                            }
                            display.pending_extensions[index] = Some(desired);
                        }
                    }
                    accessory_used |= input.own_accessories.contains(&true);
                    display.update_input(&input);
                    for (pending, pulse) in display.home_pulses.iter_mut().zip(home_pulses) {
                        *pending |= pulse;
                    }
                    sample_input = false;
                }
                let budget = args
                    .max_cycles
                    .unwrap_or(u64::MAX)
                    .saturating_sub(machine.time())
                    .min(200_000);
                if budget == 0 {
                    return Err("guest reached the cycle limit".into());
                }
                let idle_skipped = machine.idle_signature();
                let stop = machine.run(budget);
                if auto_enabled {
                    bridge.guest_cycles.store(machine.time(), Ordering::Relaxed);
                }
                needs_pacing |= machine.idle_signature() != idle_skipped;
                persist(&mut area, &mut machine, false)?;
                cards.persist(&mut machine, false)?;
                let kept = area.as_mut().is_some_and(StorageArea::take_kept);
                if let Some(text) = cards
                    .take_notice()
                    .or_else(|| kept.then(|| super::states::NEWER_KEPT.into()))
                    // Who loads a slot wants the older saves.
                    .filter(|text| resumed || text != super::states::NEWER_KEPT)
                {
                    status(text);
                }
                machine.complete_wii_reads(disc)?;
                // Before the match, so a slice that stops the title still prints its log.
                lines.send(std::mem::take(&mut host.0.borrow_mut().log));
                match stop {
                    Stop::Budget => {}
                    Stop::Halted(code) => {
                        super::ending::trouble(
                            super::ending::Cause::Finished,
                            format_args!("the game's code halted with {code:#x}"),
                        );
                        return Ok(None);
                    }
                    Stop::Stm(action, argument) => {
                        lines.line(format!("stm action={action:?} argument={argument:#010x}"));
                        if input.guest_home && action == alchemii_wii::services::StmAction::HotReset
                        {
                            restart = true;
                            continue;
                        }
                        if super::disc_title(disc) == super::HOME_TITLE {
                            leaving(super::HOME_TITLE);
                            let restarts = action == alchemii_wii::services::StmAction::HotReset;
                            return Ok(Some(if restarts {
                                super::HOME_TITLE
                            } else {
                                super::launch::SWITCHED_OFF
                            }));
                        }
                        super::ending::trouble(
                            super::ending::Cause::Finished,
                            format_args!("the game asked for {action:?} ({argument:#x})"),
                        );
                        return Ok(None);
                    }
                    Stop::Launch(title) => {
                        leaving(title);
                        return Ok(Some(title));
                    }
                    Stop::LaunchDisc(code) => {
                        let title = super::started_disc(disc, code);
                        leaving(title);
                        return Ok(Some(title));
                    }
                    Stop::FormatRefused(path) => {
                        super::ending::trouble(super::ending::Cause::FormatRefused, path);
                        return Ok(None);
                    }
                    Stop::Fatal(error) => return Err(error),
                    Stop::Waiting(request) => machine.complete(disc, request)?,
                }
                for diagnostic in machine.take_diagnostics() {
                    eprintln!("{diagnostic}");
                }
                let mut display = host.0.borrow_mut();
                if display.rumble.iter().any(Option::is_some) {
                    let mut out = bridge.output.lock().expect("window state lock");
                    for (slot, item) in display.rumble.iter_mut().enumerate() {
                        if let Some(on) = item.take() {
                            out.rumble[slot] = Some(on);
                        }
                    }
                }
                if display.remote_output.iter().any(Option::is_some) {
                    let mut out = bridge.output.lock().expect("window state lock");
                    for (slot, item) in display.remote_output.iter_mut().enumerate() {
                        if let Some(state) = item.take() {
                            out.remote_output[slot] = Some(state);
                        }
                    }
                }
                let field_timing = if let Some(gpu) = &gpu {
                    // Mirror mode produces a software field to yield the guest. The worker
                    // owns presentation, and pacing uses the guest's submission time.
                    display.frame = None;
                    let finished = gpu.finished_frames(super::gpu::OUTSTANDING_FIELDS)?;
                    if let (Some(link), Some(frame)) = (&link, finished.last()) {
                        link.set_picture_size([
                            frame.width,
                            frame.height * if frame.interlaced { 2 } else { 1 },
                        ]);
                    }
                    let submitted = gpu.submitted_frames() as usize;
                    if submitted > fields {
                        fields = submitted;
                        gpu.last_submitted_field()
                    } else {
                        None
                    }
                } else {
                    display.frame.take().map(|field| {
                        if let Some(link) = &link {
                            let frame = &field.frame;
                            link.set_picture_size([
                                frame.width,
                                frame.height * if frame.interlaced { 2 } else { 1 },
                            ]);
                        }
                        let timing = (field.frame.time, field.frame.field_cycles);
                        let mut output = bridge.output.lock().expect("UI output lock");
                        if let Some(timing) = software_policy.take() {
                            output.frame = None;
                            output.paced_fields.clear();
                            output.display_policy = Some((timing, config.core_hz));
                        }
                        if presentation_mode == FramePacing::Guest {
                            output.paced_fields.push_back(field);
                        } else {
                            output.frame = Some(field);
                        }
                        fields += 1;
                        timing
                    })
                };
                if let Some((slot, slices)) = &mut pending_save {
                    *slices += 1;
                    // A field ends within about 40 slices; a guest that shows none saves anyway.
                    if field_timing.is_some() || *slices > 400 {
                        let slot = *slot;
                        pending_save = None;
                        if let Some(store) = &store {
                            drop(display);
                            let saved = store.save(
                                super::states::Which::Slot(slot),
                                fields as u64,
                                &[],
                                &mut machine,
                            );
                            let slots = publish_slots(store);
                            if saved.is_ok()
                                && let Some(link) = &link
                                && let Some(&Some(created)) = slots.get(usize::from(slot) - 1)
                            {
                                link.pictures.want(super::state_pictures::Job {
                                    directory: store.directory().to_owned(),
                                    slot,
                                    created,
                                    bounds: Arc::clone(&bridge.viewport),
                                });
                                // The picture is drawn once more, for this; a software picture
                                // by the UI thread.
                                if let Some(gpu) = &gpu {
                                    gpu.resize(size);
                                }
                            }
                            status(match saved {
                                Ok(()) => format!("Saved to slot {slot}."),
                                Err(error) => format!("Couldn't save slot {slot}: {error}"),
                            });
                            display = host.0.borrow_mut();
                        }
                    }
                }
                if let Some((time, field_cycles)) = field_timing {
                    super::io_trace::set_field(fields as u64);
                    next_field = Some(time.saturating_add(field_cycles));
                    needs_pacing = true;
                    sample_input = true;
                    if let Some(record) = &play_record {
                        if input_recorder
                            .as_ref()
                            .is_some_and(|input| input.borrow().failed())
                        {
                            drop(display);
                            let _ = end_recording(&mut play_record, "It couldn't be written");
                        } else {
                            show_recording(Some(record.seconds(machine.time())));
                        }
                    }
                    // Spec 06 section 4's figures for the in-game overlay, twice a second.
                    let elapsed = figures.0.elapsed();
                    if elapsed >= Duration::from_millis(500) {
                        let seconds = elapsed.as_secs_f64();
                        let guest = machine.time().saturating_sub(figures.1) as f64
                            / f64::from(config.core_hz);
                        let [translated, fallback] = machine.executed();
                        let translated = translated.saturating_sub(figures.3);
                        let fallback = fallback.saturating_sub(figures.4);
                        let queued = audio_queue.as_ref().map_or(0, |queue| queue.len());
                        bridge.output.lock().expect("window state lock").speed = Some(Speed {
                            speed: guest / seconds,
                            field_ms: 1000.0 * seconds
                                / fields.saturating_sub(figures.2).max(1) as f64,
                            audio_ms: queued as f64 * 8.0 / 48.0,
                            fallback: fallback as f64 / (translated + fallback).max(1) as f64,
                        });
                        figures = (
                            Instant::now(),
                            machine.time(),
                            fields,
                            machine.executed()[0],
                            machine.executed()[1],
                        );
                    }
                    if args.frames.is_some_and(|limit| fields >= limit) {
                        if args.stats {
                            eprintln!(
                                "translated={} fallback={}",
                                machine.executed()[0],
                                machine.executed()[1]
                            );
                        }
                        return Ok(None);
                    }
                }
            }
        })();
        if args.stats {
            machine.print_stats();
        }
        super::trace_handoff("place kept");
        machine.finish()?;
        waits.print();
        let storage_outcome = persist(&mut area, &mut machine, true);
        let card_outcome = cards.persist(&mut machine, true);
        super::trace_handoff("saves queued");
        let input_record_outcome = if play_record.is_some() {
            let reason = match &outcome {
                Ok(None) => "The game was closed".to_owned(),
                Ok(Some(_)) => "The game went to the menu or another game".to_owned(),
                Err(error) => format!("The game stopped: {error}"),
            };
            end_recording(&mut play_record, &reason)
        } else {
            input_recorder
                .as_ref()
                .map_or(Ok(()), |input| input.borrow_mut().finish())
        };
        if args.stats
            && let Some(gpu) = &gpu
        {
            // The same GPU lines as a headless run, so windowed submissions can be compared.
            use std::sync::atomic::Ordering::Relaxed;
            eprintln!(
                "gpu_efb_snapshots={} gpu_copy_reads={}",
                gpu.statistics.efb_snapshots.load(Relaxed),
                gpu.statistics.copy_reads.load(Relaxed)
            );
            gpu.statistics
                .fields
                .lock()
                .expect("GPU statistics lock")
                .print();
        }
        // The report's stack walk may need bytes still held by the GPU worker.
        if args.report.is_some() {
            machine.resolve_report_stack();
        }
        if let Some(gpu) = &mut gpu {
            gpu.finish()?;
        }
        if let Some(recorder) = &recorder {
            recorder.finish()?;
        }
        let underruns = audio_underruns
            .as_ref()
            .map(|count| count.load(Ordering::Relaxed));
        if args.stats
            && let Some(count) = underruns
        {
            eprintln!("audio_underruns={count}");
        }
        if let Some(path) = &args.report {
            let display = host.0.borrow();
            let transport = display.transport.as_ref().expect("report requested");
            let fields = gpu
                .as_ref()
                .map_or(fields as u64, super::gpu::Worker::submitted_frames);
            let mut report = machine.report(
                transport,
                fields,
                outcome.as_ref().err().map(String::as_str),
                args.fast,
                underruns.unwrap_or_default(),
            )?;
            let calibration = preferences
                .as_ref()
                .map(|state| state.lock().expect("window state lock"));
            if let Some(diagnostics) = calibration.as_deref().and_then(Calibration::diagnostics)
                && let serde_json::Value::Object(fields) = &mut report
            {
                fields.insert(
                    "automatic_pointer_calibration".into(),
                    serde_json::to_value(diagnostics).map_err(|error| error.to_string())?,
                );
            }
            super::capture::write_json(path, &report)?;
        }
        super::trace_handoff("graphics finished");
        if let Err(error) = &outcome {
            super::ending::trouble(super::ending::Cause::Failed, error);
        }
        let launch = outcome?;
        storage_outcome
            .and(card_outcome)
            .and(input_record_outcome)?;
        Ok(launch)
    };

    let mut figures = Speed::default();
    let mut sent_figures = figures;
    let mut pad_navigation = super::pad_navigation::PadNavigation::default();
    let mut phones = super::host::MenuPhones::default();
    let mut menu_gates = [MenuGate::default(); SLOTS];
    let mut remote_gates = [ButtonGate::default(), ButtonGate::default()];
    let swing_clock = Instant::now();
    let mut dsu_gates = Default::default();
    let edit_preference =
        |_: &serde_json::Value, update: &dyn Fn(&serde_json::Value) -> serde_json::Value| {
            edit_preferences(preference_path.as_ref().map_err(Clone::clone)?, update)
        };
    let exit = thread::scope(|scope| {
        let worker = scope.spawn(|| run_guest(&bridge));
        let mut previous = [false; 2];
        let mut sync_sent = 0;
        let mut last_tick = Instant::now();
        let mut shown_size = first_size;
        let mut escape_held = false;
        let mut guide_held = false;
        // HOME keeps menu input and navigation while pairing advances the guest.
        let mut host_paused = false;
        let mut sync_until = None;
        let mut paused_tick = Instant::now();
        let mut recenter_held = false;
        let mut guest_home = started_guest_home;
        let mut home_buttons = home_button::Router::default();
        let mut auto_bound_held = [0; 3];
        let mut calibration_status = String::new();
        let mut guest_status = String::new();
        if accessories_off {
            eprintln!("{ACCESSORIES_OFF}");
            if let Some(link) = &shell.host {
                link.event(HostEvent::Status(ACCESSORIES_OFF.into()));
            }
        }
        let mut mark: Option<Arc<MarkPicture>> = None;
        let mut quit = false;
        let mut playback = (false, 0);
        let mut heartbeat = 0u64;
        // The players' memory for this game changed: save it.
        let mut remember = false;
        spawn_session_watch(shell.host.clone());
        while !worker.is_finished() && !shell.closed && !shell.key("q") && !quit {
            let mut pass_timer = PassTimer::start();
            if let Some(event_loop) = &mut event_loop {
                if let PumpStatus::Exit(_) =
                    event_loop.pump_app_events(Some(Duration::from_millis(2)), &mut shell)
                {
                    break;
                }
            } else {
                shell.pump_host(Duration::from_millis(2));
            }
            PassTimer::mark(&mut pass_timer, "pump");
            if super::ending::requested() || radio.as_ref().is_some_and(|r| r.failed()) {
                break;
            }
            let now = Instant::now();
            let dt = now.saturating_duration_since(last_tick).as_secs_f32();
            last_tick = now;

            if let Some(real) = &mut real {
                real.poll(now.saturating_duration_since(started).as_millis() as u64);
                lines.send(real.drain_logs());
            }
            if let Some(pads) = &mut pads {
                pads.poll();
                lines.send(pads.drain_logs());
                if super::pads::quit_requested() {
                    break;
                }
            }
            let pad_samples: [Option<PadSample>; SLOTS] =
                std::array::from_fn(|slot| pads.as_ref().and_then(|pads| pads.sample(slot)));
            if dsu.tick() {
                controllers_published = None;
            }
            let (resolved, dsu_routes) =
                resolve_ports(&saved_ports, pads.as_mut(), real.as_mut(), &dsu);
            own = own_accessories(own, &saved_ports, given_accessories, &resolved);
            let mut accessories = <[Option<remote::Accessory>; 4]>::default();
            if let Some(real) = &mut real {
                real.set_own_accessories(own);
                accessories = real.accessories();
                for (port, accessory) in accessories.iter().enumerate() {
                    if accessory.as_ref().is_some_and(|own| own.take_silent()) {
                        guest_status = format!(
                            "No accessory answers on Wii Remote {}. Check that it is plugged in.",
                            port + 1
                        );
                    }
                }
            }
            if let Some(link) = &shell.host
                && controllers_published
                    .is_none_or(|at| now.saturating_duration_since(at) >= CONTROLLERS_EVERY)
            {
                controllers_published = Some(now);
                link.set_controllers(super::host::ControllerStatus {
                    config: controls_path.clone(),
                    explicit_config: explicit_config.clone(),
                    user_settings: preference_path.as_ref().ok().cloned(),
                    gamepads: pads.as_ref().map(Pads::devices).unwrap_or_default(),
                    real_remotes: real
                        .as_deref()
                        .map_or([false; 4], |real| real.driver_slots()),
                    real_remote_support: real.is_some(),
                    dsu_touch: dsu_touch(&dsu),
                    dsu_overridden: dsu.overridden_by_config(),
                    dsu: dsu.status(),
                    poses: remembered.map(|player| player.pose),
                    motion_plus_override: given_motion_plus,
                    extensions: if is_wii {
                        let input = bridge.input.lock().expect("window state lock").clone();
                        std::array::from_fn(|index| {
                            if input.own_accessories[index] {
                                return Some("Own accessories");
                            }
                            let fallback = args.remote_extensions[index];
                            Some(extension_name(input.remote_topology(index, fallback).0))
                        })
                    } else {
                        [None; 4]
                    },
                });
            }
            let port_inputs: [PortInputs; SLOTS] = std::array::from_fn(|slot| {
                PortInputs::routed(&resolved, slot, |position| pad_samples[position])
            });
            let real_sources = real_driven(&resolved);
            let classics = classic(&plugged);
            let sample_dsu = |dsu: &mut DsuManager| {
                route_dsu(
                    &dsu.sample_with_real_remotes(real_sources, classics),
                    &resolved,
                    motion_plus,
                )
            };
            if playback.0 {
                dsu.clear_pointer_integration();
            }
            if let Some(radio) = &radio {
                radio.poll_sync();
                for _ in sync_sent..shell.sync_presses {
                    radio.sync();
                }
                sync_sent = shell.sync_presses;
            }
            let keys = [shell.key("p"), shell.key("f5")];
            let bounds = screen
                .as_ref()
                .and_then(|screen| screen.viewport(shell.size()))
                .or(*bridge.viewport.lock().expect("picture viewport lock"))
                .unwrap_or_else(|| shell.bounds(false));
            let pointer = shell.mouse.pointer(bounds);
            let primary_press = shell.mouse.take_primary_press(bounds);
            let real_remotes = real.as_ref().map_or([None; 4], |real| real.inputs());
            let mut dsu_frame = sample_dsu(&mut dsu);
            let mut calibration = preferences
                .as_ref()
                .map(|state| state.lock().expect("window state lock"));
            if let Some(calibration) = &mut calibration {
                calibration.set_source(real_remotes[0].is_none());
                if auto_enabled {
                    let time = bridge.guest_cycles.load(Ordering::Relaxed) as f64
                        / f64::from(config.core_hz);
                    calibration.tick(time, now.duration_since(started).as_secs_f64());
                    if let Some(observations) = &observations
                        && let Ok(frame) = observations.try_recv()
                    {
                        calibration.observe(frame.time, frame.size, frame.rgb);
                    }
                    calibration.save_fit(edit_preference);
                }
            }
            let calibration_view = calibration
                .as_deref()
                .map_or_else(calibration::View::default, Calibration::view);
            if calibration_view.stage == calibration::Stage::MarkReady {
                if mark.is_none()
                    && let Some(([width, height], rgb)) =
                        calibration.as_deref().and_then(Calibration::mark_picture)
                {
                    mark = Some(Arc::new(MarkPicture {
                        size: [width as u32, height as u32],
                        rgba: rgb
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .flat_map(|&[r, g, b]| [r, g, b, 255])
                            .collect(),
                    }));
                }
            } else {
                mark = None;
            }
            let wall = now.duration_since(started).as_secs_f64();
            // Home or Guide on a pad opens the shell's HOME screen.
            let home_held = pad_samples
                .iter()
                .flatten()
                .any(|sample| sample.values[alchemii_gui::pads::HOME] > 0.5)
                || dsu.guide_held();
            // Without a shell there are no menus: Escape quits, F1 returns to the home screen
            // (spec 07 section 2).
            let escape = shell.key("escape");
            if shell.host.is_none() && escape && !escape_held {
                quit = true;
            }
            escape_held = escape;
            let mut return_home = shell.key("f1");
            // With a shell, HOME and Guide open the shell's HOME screen, and the shell's
            // commands steer the session.
            let mut host_pause = None;
            let mut save_recording = false;
            let mut stop_recording = None;
            let mut host_motion = None;
            let mut host_reset = false;
            let mut state_request = None;
            PassTimer::mark(&mut pass_timer, "pads, real Remotes, calibration");
            heartbeat += 1;
            if heartbeat.is_multiple_of(500) && rune_stats() {
                pause_log(&format!(
                    "session loop {heartbeat}, host {:?}",
                    shell.host.as_deref().map(|link| link as *const HostLink)
                ));
            }
            if let Some(link) = &shell.host {
                if !guest_home && home_held && !guide_held {
                    link.event(HostEvent::Home);
                }
                for command in link.take_commands() {
                    match command {
                        HostCommand::Pause(on) => {
                            pause_log(if on {
                                "session: pause"
                            } else {
                                "session: resume"
                            });
                            host_pause = Some(on);
                            host_paused = on;
                            sync_until = None;
                        }
                        HostCommand::SyncUntil(deadline) => {
                            if host_paused && let Some(radio) = &radio {
                                radio.sync();
                                sync_until = Some(deadline);
                                host_pause = Some(false);
                            }
                        }
                        HostCommand::Reset => host_reset = true,
                        HostCommand::SaveRecording => save_recording = true,
                        HostCommand::StopRecording => {
                            stop_recording = Some(STOPPED);
                        }
                        HostCommand::SetMotion { motion } => {
                            host_motion = Some(motion);
                            swing_strength = f64::from(motion.strength.clamp(5, 20)) / 10.;
                            nunchuk_plugged = motion.extensions[0] == Some(true);
                            for (index, on) in motion.extensions.into_iter().enumerate() {
                                let Some(on) = on else { continue };
                                let kind = nunchuk_kind(on);
                                if plugged[index] == kind {
                                    continue;
                                }
                                plugged[index] = kind;
                                if automatic(&saved_ports, index) {
                                    nunchuk_watch[index].kept_out = !on;
                                    remembered[index].nunchuk = on;
                                    remember = true;
                                }
                            }
                        }
                        HostCommand::SetPose { player, pose } => {
                            if let Some(player) = remembered.get_mut(usize::from(player)) {
                                player.pose = Some(pose);
                                remember = true;
                            }
                            dsu.poses = remembered.map(|player| player.pose);
                            controllers_published = None;
                        }
                        HostCommand::Menu => return_home = true,
                        HostCommand::Quit => quit = true,
                        HostCommand::ReloadControllers => {
                            let status = match controls_path.as_deref().map(|path| {
                                read_controller_settings(path, explicit_config.as_deref())
                            }) {
                                None => "No settings file to read controllers from.".to_owned(),
                                Some(Err(error)) => error,
                                Some(Ok(reload)) => {
                                    saved_ports = reload.ports;
                                    let own_wanted = saved_ports.own_accessory.contains(&true);
                                    if recording {
                                        saved_ports.own_accessory = [false; 4];
                                    }
                                    mapping = reload.mapping;
                                    guest_home = is_wii && reload.guest_home;
                                    swing_strength = reload.swing;
                                    if reload.orientation != orientation {
                                        orientation = reload.orientation;
                                        motion = [MotionProcessor::new(orientation); SLOTS];
                                    }
                                    let mut later = Vec::new();
                                    if recording && own_wanted {
                                        later.push("Remotes' own accessories".into());
                                    }
                                    if let Err(error) = dsu.apply_in_memory(reload.dsu) {
                                        later.push(format!("DSU: {error}"));
                                    }
                                    let current = link.motion();
                                    let mut extensions = current.map(|m| m.extensions);
                                    for (port, choice) in saved_ports.extension.iter().enumerate() {
                                        if wii_play
                                            && !given_motion_plus[port]
                                            && saved_ports.motion_plus[port] != motion_plus[port]
                                        {
                                            later.push(format!("Remote {}'s MotionPlus", port + 1));
                                        }
                                        if wii_play && given[port] {
                                            continue;
                                        }
                                        let wanted = match choice {
                                            ports::Extension::Game
                                                if automatic(&saved_ports, port) =>
                                            {
                                                nunchuk_kind(remembered[port].nunchuk)
                                            }
                                            ports::Extension::Game => started_extensions[port],
                                            ports::Extension::None => remote::ExtensionKind::None,
                                            ports::Extension::Nunchuk => {
                                                remote::ExtensionKind::Nunchuk
                                            }
                                            ports::Extension::Classic => {
                                                remote::ExtensionKind::Classic
                                            }
                                        };
                                        let live = match wanted {
                                            remote::ExtensionKind::None => Some(false),
                                            remote::ExtensionKind::Nunchuk => Some(true),
                                            _ => None,
                                        };
                                        match (&mut extensions, live) {
                                            (Some(extensions), Some(on))
                                                if extensions[port].is_some() =>
                                            {
                                                extensions[port] = Some(on);
                                                plugged[port] = wanted;
                                            }
                                            // A GameCube game has no Remotes to change.
                                            (Some(_), _) if wanted != started_extensions[port] => {
                                                later.push(format!(
                                                    "Remote {}'s extension",
                                                    port + 1
                                                ))
                                            }
                                            _ => {}
                                        }
                                    }
                                    if let (Some(current), Some(extensions)) = (current, extensions)
                                        && extensions != current.extensions
                                    {
                                        let motion = super::host::MotionSettings {
                                            extensions,
                                            strength: (swing_strength * 10.).round() as u8,
                                        };
                                        link.set_motion(motion);
                                        host_motion = Some(motion);
                                        nunchuk_plugged = extensions[0] == Some(true);
                                    }
                                    if reload.real_remotes != started_real_remotes {
                                        later.push("Real Remotes on or off".into());
                                    }
                                    controllers_published = None;
                                    if later.is_empty() {
                                        "Controller settings applied.".to_owned()
                                    } else {
                                        format!(
                                            "Controller settings applied. After a restart: {}.",
                                            later.join(", ")
                                        )
                                    }
                                }
                            };
                            link.event(HostEvent::Status(status));
                        }
                        HostCommand::DsuCalibrate {
                            server,
                            slot,
                            action,
                        } => {
                            let (server, slot) = (usize::from(server), usize::from(slot));
                            let status = match action {
                                super::host::DsuCalibration::MotionSign => dsu
                                    .calibrate_motion(server, slot)
                                    .map(|_| alchemii_dsu::LEVEL_SAVED.to_owned()),
                                super::host::DsuCalibration::Bounds(a, b) => dsu
                                    .calibrate_touch_corners(server, slot, a, b)
                                    .map(|_| "Touch bounds saved.".to_owned()),
                            };
                            link.event(HostEvent::Status(status.unwrap_or_else(|error| error)));
                        }
                        HostCommand::SaveState(slot) => {
                            state_request = Some(StateRequest::Save(slot));
                        }
                        HostCommand::LoadState(slot) => {
                            state_request = Some(StateRequest::Load(slot));
                        }
                        HostCommand::StartFresh => state_request = Some(StateRequest::Fresh),
                        HostCommand::ReloadSettings => {
                            let result = (|| -> Result<String, String> {
                                let context =
                                    link.settings_context().ok_or("Settings are unavailable.")?;
                                let reloaded = reload_settings(
                                    context,
                                    &args,
                                    display_values,
                                    overlay.is_some(),
                                )?;
                                let mut options = reloaded.display;
                                if args.play_record.is_some() {
                                    options.image.msaa = 1;
                                    options.image.anisotropy = 1;
                                    if options.image.scale != live_display.image.scale {
                                        // Before the guest can take the edit.
                                        let mut input =
                                            bridge.input.lock().expect("window state lock");
                                        input.stop_recording = Some("The resolution was changed");
                                    }
                                }
                                if options != live_display {
                                    if let Some(overlay) = &overlay {
                                        overlay.prepare_display(options)?;
                                    }
                                    if let Some(screen) = &mut screen {
                                        screen.set_display(options);
                                    }
                                    *bridge.display_edit.lock().expect("window state lock") =
                                        Some((options.aspect, options.timing));
                                    live_display = options;
                                }
                                if let Some(sound) = &live_sound {
                                    sound.set(reloaded.volume, reloaded.mute);
                                }
                                Ok(if reloaded.restart.is_empty() {
                                    "Settings applied.".into()
                                } else {
                                    format!("After a restart: {}.", reloaded.restart.join(", "))
                                })
                            })();
                            link.event(HostEvent::Status(result.unwrap_or_else(|error| error)));
                        }
                        HostCommand::Pointer(action) => {
                            use super::host::PointerAction;
                            let status = match (action, &mut calibration) {
                                (PointerAction::RecenterDsu, _) => {
                                    dsu.recenter_pointer();
                                    dsu_frame = sample_dsu(&mut dsu);
                                    "Phone pointer recentered.".to_owned()
                                }
                                (_, None) => {
                                    "This game's pointer has no calibration to change.".to_owned()
                                }
                                (PointerAction::ResetCalibration, Some(calibration)) => {
                                    match calibration.action(
                                        calibration::RESET,
                                        [0.0; 2],
                                        edit_preference,
                                    ) {
                                        Ok(()) => "Pointer calibration reset.".to_owned(),
                                        Err(error) => error,
                                    }
                                }
                                (PointerAction::ClearAutomatic, Some(calibration)) => {
                                    let _ = calibration.action(
                                        calibration::AUTO_CLEAR,
                                        [0.0; 2],
                                        edit_preference,
                                    );
                                    "Automatic calibration cleared.".to_owned()
                                }
                            };
                            link.event(HostEvent::Status(status));
                        }
                    }
                }
                for action in link.take_calibrations() {
                    let Some(calibration) = &mut calibration else {
                        continue;
                    };
                    let automatic = calibration.view().automatic;
                    let result = match action {
                        CalibrationAction::Start => {
                            calibration.action(calibration::START, [0.0; 2], edit_preference)
                        }
                        CalibrationAction::StartAuto => calibration.announce_auto(wall),
                        CalibrationAction::Target(point) => {
                            calibration.action(calibration::TARGET, point, edit_preference)
                        }
                        CalibrationAction::Save => {
                            calibration.action(calibration::SAVE, [0.0; 2], edit_preference)
                        }
                        CalibrationAction::Undo => {
                            calibration.action(calibration::UNDO, [0.0; 2], edit_preference)
                        }
                        CalibrationAction::MarkStart => calibration.start_mark(wall),
                        CalibrationAction::MarkCancel => {
                            calibration.action(calibration::MARK_CANCEL, [0.0; 2], edit_preference)
                        }
                        CalibrationAction::Retry if automatic => calibration.start_auto(wall),
                        CalibrationAction::Retry => {
                            calibration.action(calibration::RETRY, [0.0; 2], edit_preference)
                        }
                        CalibrationAction::Cancel => {
                            calibration.action(calibration::CANCEL, [0.0; 2], edit_preference)
                        }
                    };
                    calibration_status = match result {
                        Ok(()) => calibration.view().status.into(),
                        Err(error) => error,
                    };
                }
                if sync_until.is_some_and(|deadline| now >= deadline) {
                    sync_until = None;
                    host_pause = Some(true);
                }
                if host_paused {
                    if now.duration_since(paused_tick) >= Duration::from_millis(100) {
                        paused_tick = now;
                        link.tick();
                    }
                    let samples: Vec<_> = (0..SLOTS)
                        .map(|slot| pads.as_ref().and_then(|pads| pads.sample(slot)))
                        .collect();
                    let (steps, point) = phones.poll(&mut dsu, now);
                    for input in pad_navigation.step(&samples, now).into_iter().chain(steps) {
                        link.event(HostEvent::Navigate(input));
                    }
                    if let Some(point) = point {
                        link.event(HostEvent::Point(point));
                    }
                } else {
                    phones.close(&mut dsu);
                }
            }
            guide_held = home_held;
            let mouse_pressed = shell.mouse.take_pressed();
            let bound_held = if calibration_view.stage == calibration::Stage::Probing {
                let [keys, pad] = mapping
                    .sample(Some(&shell), port_inputs[0].remote_pad, None)
                    .bindings_held;
                let dsu_buttons = dsu_frame.remotes[0].map_or(0, |remote| {
                    u64::from(remote.mapped.buttons)
                        | (u64::from(remote.mapped.nunchuk_buttons) << 16)
                        | (u64::from(remote.mapped.classic_buttons) << 24)
                });
                [u64::from(keys), u64::from(pad), dsu_buttons]
            } else {
                // What is already held when an attempt starts is not a press.
                [u64::MAX; 3]
            };
            let bound_pressed = bound_held
                .into_iter()
                .zip(auto_bound_held)
                .any(|(new, old)| new & !old != 0);
            auto_bound_held = bound_held;
            // An open calibration takes the picture's clicks: samples and the mark, or any
            // press cancels the automatic probe. The shell draws the screen and sends the rest.
            if calibration_view.open()
                && let Some(calibration) = &mut calibration
            {
                let command = if calibration_view.stage == calibration::Stage::Probing
                    && (mouse_pressed || bound_pressed)
                {
                    Some((calibration::CANCEL, [0.0; 2]))
                } else if calibration_view.sampling() {
                    primary_press.map(|point| (calibration::SAMPLE, point))
                } else if calibration_view.stage == calibration::Stage::MarkReady {
                    primary_press.map(|point| (calibration::MARK_SAMPLE, point))
                } else {
                    None
                };
                if let Some((action, point)) = command {
                    calibration_status = match calibration.action(action, point, edit_preference) {
                        Ok(()) => calibration.view().status.into(),
                        Err(error) => error,
                    };
                }
            }
            let reset = shell.key("r");
            let current_view = calibration
                .as_deref()
                .map_or_else(calibration::View::default, Calibration::view);
            drop(calibration);
            if let Some(link) = &shell.host {
                if calibration_view.open() && !current_view.open() && !calibration_status.is_empty()
                {
                    link.event(HostEvent::Status(std::mem::take(&mut calibration_status)));
                }
                let screen = current_view.open().then(|| CalibrationScreen {
                    stage: match current_view.stage {
                        calibration::Stage::Invalid => CalibrationStage::Invalid,
                        calibration::Stage::Preview => CalibrationStage::Preview,
                        calibration::Stage::Probing => CalibrationStage::Probing,
                        calibration::Stage::Marking => CalibrationStage::Marking,
                        calibration::Stage::MarkReady => CalibrationStage::MarkReady,
                        calibration::Stage::Saved => CalibrationStage::Saved,
                        calibration::Stage::Failed => CalibrationStage::Failed,
                        _ => CalibrationStage::Sampling,
                    },
                    prompt: current_view.prompt.into(),
                    status: calibration_status.clone(),
                    target: current_view.target,
                    automatic: current_view.automatic,
                    markable: current_view.markable,
                    picture: bounds,
                    mark: mark.clone(),
                });
                link.set_calibration(CalibrationState {
                    available: current_view.available,
                    auto_available: current_view.auto_available,
                    screen,
                });
            }
            let recenter = mapping.recenter_key(&shell);
            if recenter && !recenter_held && !current_view.open() {
                dsu.recenter_pointer();
                dsu_frame = sample_dsu(&mut dsu);
            }
            recenter_held = recenter;
            let blocked = calibration_view.blocks() || current_view.blocks();
            if let Some(window) = &window {
                window.set_cursor_visible(
                    !((current_view.sampling()
                        || matches!(
                            current_view.stage,
                            calibration::Stage::Probing
                                | calibration::Stage::Marking
                                | calibration::Stage::MarkReady
                        ))
                        && pointer.is_some()),
                );
            }
            let swing = mapping.swing(&shell, nunchuk_plugged, swing_strength);
            let mouse = shell.mouse.sample(
                bounds,
                swing,
                blocked,
                swing_clock.elapsed().as_secs_f64() * 1000.0,
            );
            let pointer = mouse.pointer;
            let mouse_buttons = mouse.buttons;
            PassTimer::mark(&mut pass_timer, "host commands, menus, mouse");
            let real_topology = real.as_ref().map_or([None; 4], |real| real.topology());
            let size = shell.size();
            if size != shown_size {
                shown_size = size;
                if let Some(screen) = &mut screen {
                    screen.resize(size);
                }
            }
            {
                let mut state = bridge.input.lock().expect("window state lock");
                let mut changed = return_home;
                state.return_home |= return_home;
                if let Some(paused) = host_pause {
                    pause_log(if paused {
                        "session: guest paused"
                    } else {
                        "session: guest resumed"
                    });
                    state.paused = paused;
                    changed = true;
                }
                if save_recording {
                    state.save_recording += 1;
                    changed = true;
                }
                if stop_recording.is_some() {
                    state.stop_recording = stop_recording;
                    changed = true;
                }
                if let Some(motion) = host_motion {
                    state.emulated = motion.extensions.map(|on| {
                        on.map(|on| {
                            if on {
                                remote::ExtensionKind::Nunchuk
                            } else {
                                remote::ExtensionKind::None
                            }
                        })
                    });
                    changed = true;
                }
                if host_reset {
                    state.reboot += 1;
                    changed = true;
                }
                if let Some(request) = state_request {
                    state.state_request = (state.state_request.0 + 1, Some(request));
                    changed = true;
                }
                if !current_view.open() && keys[0] && !previous[0] {
                    state.paused = !state.paused;
                    changed = true;
                }
                if !current_view.open() && keys[1] && !previous[1] {
                    state.reboot += 1;
                    changed = true;
                }
                changed |= size != state.size;
                state.size = size;
                state.pointer = pointer;
                state.mouse_buttons = mouse_buttons;
                state.real_remotes = real_remotes;
                state.real_topology = real_topology;
                state.own_accessories = own;
                state.accessories = accessories;
                state.dsu_extensions = routed_dsu_extensions(
                    &saved_ports,
                    dsu.configured_remote_extensions(),
                    &dsu_routes,
                );
                state.reset = reset && !current_view.open();
                let current = (state.paused, state.reboot);
                if current != playback {
                    if current.0 || current.1 != playback.1 {
                        dsu.clear_pointer_integration();
                        dsu_frame = sample_dsu(&mut dsu);
                    }
                    if let Some(pacer) = &mut window_pacer {
                        pacer.reset();
                    }
                    playback = current;
                }
                state.players = sample_routed_players(
                    &mapping,
                    &shell,
                    port_inputs,
                    &dsu_frame,
                    &mut motion,
                    dt,
                    Some((&mut remote_gates, blocked)),
                    Some((&mut dsu_gates, blocked)),
                );
                for (slot, gate) in menu_gates.iter_mut().enumerate() {
                    let state = &mut *state;
                    gate.apply(
                        state.players[slot].as_mut(),
                        state.real_remotes[slot].as_mut(),
                        host_paused,
                    );
                }
                for (index, watch) in nunchuk_watch.iter_mut().enumerate() {
                    let bare = plugged[index] == remote::ExtensionKind::None
                        && state.real_topology[index].is_none()
                        && state.dsu_extensions[index].is_none()
                        && automatic(&saved_ports, index);
                    let Some(player) = state.players[index]
                        .filter(|_| bare && !state.paused && !current_view.open())
                    else {
                        watch.disarm();
                        continue;
                    };
                    let minus = player.remote_buttons.0 & remote::Buttons::MINUS != 0;
                    let extension = player.extension;
                    if !watch.used(extension.stick, extension.nunchuk_buttons, minus) {
                        continue;
                    }
                    plugged[index] = remote::ExtensionKind::Nunchuk;
                    state.emulated[index] = Some(remote::ExtensionKind::Nunchuk);
                    nunchuk_plugged |= index == 0;
                    remembered[index].nunchuk = true;
                    remember = true;
                    changed = true;
                    if let Some(link) = &shell.host
                        && let Some(mut motion) = link.motion()
                    {
                        motion.extensions[index] = Some(true);
                        link.set_motion(motion);
                    }
                }
                if let Some(link) = &shell.host {
                    state.guest_home = guest_home;
                    if home_buttons.sample(
                        &mut state,
                        home_button::Sample {
                            is_wii,
                            eligible: !blocked && shell.focused && !host_reset && !return_home,
                            menu_open: host_paused,
                            pads: &pad_samples,
                            ports: &resolved,
                            extensions: &args.remote_extensions,
                            now,
                        },
                    ) {
                        link.event(HostEvent::Home);
                    }
                }
                if let Some(player) = &mut state.players[0] {
                    player.acceleration = pointer_input::with_swing(
                        player.acceleration,
                        mouse.remote_swing,
                        pointer_input::REMOTE_RANGE,
                    );
                    player.extension.acceleration = pointer_input::nunchuk_with_swing(
                        player.extension.acceleration,
                        mouse.nunchuk_swing,
                    );
                }
                if changed {
                    bridge.changed.notify_one();
                }
            }
            if std::mem::take(&mut remember)
                && let Ok(path) = &preference_path
                && let Err(error) = players::save(path, &game, remembered)
            {
                eprintln!("settings: {error}");
            }
            previous = keys;
            PassTimer::mark(&mut pass_timer, "guest state");
            bridge.present(
                screen.as_mut(),
                &mut window_pacer,
                pads.as_mut(),
                &mut real,
                &mut guest_status,
                (
                    &mut figures,
                    observer
                        .as_ref()
                        .map(|(state, on, hz)| (*state, &**on, *hz)),
                ),
            );
            if let Some(slots) = bridge.slots.lock().expect("window state lock").take()
                && let Some(link) = &shell.host
            {
                link.set_abilities(super::host::Abilities {
                    save_states: true,
                    usb_sync: false,
                });
                link.set_slots(slots);
                if let Some(screen) = &mut screen
                    && link.pictures.wanted()
                {
                    let size = shell.size();
                    *bridge.viewport.lock().expect("picture viewport lock") = screen.viewport(size);
                    screen.resize(size);
                }
            }
            if !guest_status.is_empty() {
                let status = std::mem::take(&mut guest_status);
                match &shell.host {
                    Some(link) => link.event(HostEvent::Status(status)),
                    None => eprintln!("{status}"),
                }
            }
            PassTimer::mark(&mut pass_timer, "present");
            if let Some(link) = &shell.host
                && figures != sent_figures
            {
                sent_figures = figures;
                link.set_stats(HostSessionStats {
                    speed: figures.speed,
                    fields_per_second: 1000.0 / figures.field_ms.max(f64::EPSILON),
                    field_ms: figures.field_ms,
                    audio_ms: figures.audio_ms,
                    fallback: figures.fallback,
                });
            }
            PassTimer::finish(pass_timer, heartbeat);
        }
        bridge.input.lock().expect("window state lock").quit = true;
        bridge.changed.notify_one();
        let outcome = worker.join().map_err(|_| "desktop guest thread panicked")?;
        bridge.present(
            screen.as_mut(),
            &mut window_pacer,
            pads.as_mut(),
            &mut real,
            &mut guest_status,
            (
                &mut figures,
                observer
                    .as_ref()
                    .map(|(state, on, hz)| (*state, &**on, *hz)),
            ),
        );
        if radio.as_ref().is_some_and(|r| r.failed()) {
            return Err("USB Bluetooth input stopped. Check the adapter and relaunch.".into());
        }
        outcome.map(|title| WindowExit { title })
    });
    // Both threads have stopped; everything they printed is written before returning.
    match (exit, lines.finish()) {
        (exit, Ok(())) => exit,
        (Ok(_), Err(error)) => Err(format!("stdout: {error}")),
        (Err(reason), Err(error)) => {
            eprintln!("stdout: {error}");
            Err(reason)
        }
    }
}

/// `ALCHEMII_RUNE_STATS`: the guest thread's pause and resume steps (docs/rune-gui-rust.md).
fn pause_log(step: &str) {
    if rune_stats() {
        eprintln!("{step}");
    }
}

/// `ALCHEMII_RUNE_STATS`, read once.
fn rune_stats() -> bool {
    static STATS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *STATS.get_or_init(|| std::env::var_os("ALCHEMII_RUNE_STATS").is_some())
}

/// With `ALCHEMII_RUNE_STATS`, times the stages of one session loop pass and reports a pass
/// slower than 50 ms with where the time went.
static PASSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static STAGE: std::sync::Mutex<&'static str> = std::sync::Mutex::new("start");

/// With `ALCHEMII_RUNE_STATS`, a thread that prints the session loop's pass count and current
/// stage every second, so a stalled pass shows where it stopped.
fn spawn_session_watch(link: Option<Arc<HostLink>>) {
    if !rune_stats() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("alchemii session watch".into())
        .spawn(move || {
            let mut last = u64::MAX;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let passes = PASSES.load(Ordering::Relaxed);
                let stage = *STAGE
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let pending = link.as_ref().map(|link| link.pending());
                eprintln!(
                    "watch: passes {passes}{}, stage {stage}, pending {pending:?}",
                    if passes == last { " (stalled)" } else { "" }
                );
                last = passes;
            }
        });
}

struct PassTimer {
    start: Instant,
    last: Instant,
    marks: Vec<(&'static str, Duration)>,
}

impl PassTimer {
    fn start() -> Option<Self> {
        rune_stats().then(|| {
            let now = Instant::now();
            PassTimer {
                start: now,
                last: now,
                marks: Vec::new(),
            }
        })
    }

    fn mark(timer: &mut Option<Self>, stage: &'static str) {
        if let Some(timer) = timer {
            *STAGE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = stage;
            let now = Instant::now();
            timer.marks.push((stage, now - timer.last));
            timer.last = now;
        }
    }

    fn finish(timer: Option<Self>, pass: u64) {
        if let Some(timer) = timer {
            PASSES.fetch_add(1, Ordering::Relaxed);
            let total = timer.start.elapsed();
            if total >= Duration::from_millis(50) {
                eprintln!("session pass {pass} took {total:?}: {:?}", timer.marks);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::dsu::{DsuGameCubeSample, DsuRemoteSample, MappedGameCube, MappedRemote};
    use winit::keyboard::KeyCode;

    #[test]
    fn a_menu_keeps_its_buttons_from_the_game_until_they_are_released() {
        let player = |down: bool| {
            let mut player = Player::default();
            if down {
                player.controller.buttons = 0b11;
                player.controller.analog_buttons = [255; 2];
                player.remote_buttons.0 = remote::Buttons::A | remote::Buttons::HOME;
                player.extension.nunchuk_buttons = 1;
                player.extension.classic_buttons = remote::ClassicButtons::A;
            }
            player
        };
        let real = |down: bool| remote::Input {
            buttons: player(down).remote_buttons,
            ..Default::default()
        };
        let mut gate = MenuGate::default();
        let mut sample = |down, open| {
            let (mut player, mut real) = (player(down), real(down));
            gate.apply(Some(&mut player), Some(&mut real), open);
            (player, real)
        };
        assert_eq!(sample(true, false).0.controller.buttons, 0b11);
        // Pressed in the menu, and still held as it closes.
        for open in [true, false] {
            let (player, real) = sample(true, open);
            assert_eq!(player.controller.buttons, 0);
            assert_eq!(player.controller.analog_buttons, [0; 2]);
            assert_eq!(player.remote_buttons.0, remote::Buttons::HOME);
            assert_eq!(player.extension.nunchuk_buttons, 0);
            assert_eq!(player.extension.classic_buttons, 0);
            assert_eq!(real.buttons.0, remote::Buttons::HOME);
        }
        sample(false, false);
        let (player, real) = sample(true, false);
        assert_eq!(player.controller.buttons, 0b11);
        assert_ne!(player.remote_buttons.0 & remote::Buttons::A, 0);
        assert_ne!(real.buttons.0 & remote::Buttons::A, 0);
        // An absent player holds nothing.
        gate.apply(None, None, true);
    }

    #[test]
    fn reload_settings_resolves_presentation_and_audio_for_the_running_renderer() {
        use serde_json::json;
        let dir =
            std::env::temp_dir().join(format!("alchemii-reload-display-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let surface = display::Surface {
            vsync_on: true,
            vsync_off: true,
        };
        let mut context = super::super::host::SettingsContext {
            user: dir.join("settings.json"),
            config: dir.join("config.json"),
            explicit_config: None,
            legacy: dir.join("config.json"),
            identity: None,
            flags: Default::default(),
            capabilities: display::Capabilities {
                upscaler: display::Upscaler::Fsr1,
                gpu: Some(display::Gpu {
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
            is_wii: true,
        };
        std::fs::write(&context.user, "{}").unwrap();
        let launch = Arguments::default();
        let launch_display = context.display().unwrap().resolve(&context.capabilities);
        std::fs::write(
            &context.config,
            r#"{"volume":0.25,"mute":true,"disc_cache_mib":256}"#,
        )
        .unwrap();
        std::fs::write(
            &context.user,
            json!({
                "display_preferences_migrated": true,
                "scale": 2, "msaa": 4, "anisotropy": 8,
                "display_widescreen": "auto", "widescreen_hud": "stretch",
                "display_fit": "whole", "display_filter": "spatial", "sharpness": 0.75,
                "vsync": "off", "frame_pacing": "guest", "texture_dump": true,
            })
            .to_string(),
        )
        .unwrap();
        let live = reload_settings(&context, &launch, &launch_display, true).unwrap();
        let options = live.display;
        assert_eq!(
            (
                options.image.scale,
                options.image.msaa,
                options.image.anisotropy
            ),
            (2, 4, 8)
        );
        assert!(matches!(
            options.image.hud,
            Some(alchemii_gpu::WidescreenHud::Stretch)
        ));
        assert!(options.aspect == DisplayWidescreen::Auto);
        assert_eq!(options.filter.fit, alchemii_render::display::Fit::Whole);
        assert_eq!(
            options.filter.filter,
            alchemii_render::display::Filter::Spatial
        );
        assert_eq!(options.filter.sharpness, 0.75);
        assert_eq!(options.timing.vsync, super::super::presentation::Vsync::Off);
        assert_eq!(options.timing.pacing, FramePacing::Guest);
        assert_eq!((live.volume, live.mute), (0.25, true));
        assert_eq!(
            live.restart,
            ["Texture dumping", "VSync", "Memory for game data"]
        );

        context.flags.insert("scale".into(), json!(1));
        context.volume_override = Some(0.5);
        context.disc_memory_override = true;
        let locked = reload_settings(&context, &launch, &launch_display, true).unwrap();
        assert_eq!(locked.display.image.scale, 1);
        assert_eq!(locked.volume, 0.5);
        assert_eq!(locked.restart, ["Texture dumping", "VSync"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn dsu_remote() -> DsuRemoteSample {
        DsuRemoteSample {
            mapped: MappedRemote {
                buttons: remote::Buttons::A,
                acceleration: Some([0.25, -0.5, 0.75]),
                nunchuk_stick: [0.5, -0.5],
                nunchuk_buttons: 1,
                ..MappedRemote::default()
            },
            owns_pointer: true,
            pointer: Some([0.125, 0.75]),
            extension: remote::ExtensionKind::Nunchuk,
        }
    }

    /// Spec 06d: GameCube 1 and Remote 1 can be played by different controllers, a DSU
    /// slot can play Remote 2 whatever its saved target, and unassigned ports stay idle.

    #[test]
    fn saved_controller_settings_read_back_as_a_running_session_applies_them() {
        let dir = std::env::temp_dir().join(format!("alchemii-reload-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.json");
        std::fs::write(
            &config,
            serde_json::json!({
                "controller_ports": {
                    "remote": ["keyboard", "off", "auto", "auto"],
                    "motion_plus": [false, true]
                },
                "keyboard": { "a": "j" },
                "remote_orientation": "sideways",
                "swing_strength": 1.5,
                "real_remotes": true,
                "dsu_servers": [],
            })
            .to_string(),
        )
        .unwrap();
        let reload = read_controller_settings(&config, Some(&config)).unwrap();
        assert_eq!(reload.ports.remote[0], ports::Source::Keyboard);
        assert_eq!(reload.ports.remote[1], ports::Source::Off);
        assert_eq!(reload.ports.motion_plus, [false, true, false, false]);
        assert_eq!(
            reload.orientation,
            super::super::motion::RemoteOrientation::Sideways
        );
        assert_eq!(reload.swing, 1.5);
        assert!(reload.real_remotes);
        assert!(reload.dsu.is_empty());
        // A binding the session can't map is an error, not a silent default.
        std::fs::write(&config, r#"{"keyboard": {"nowhere": "j"}}"#).unwrap();
        assert!(read_controller_settings(&config, Some(&config)).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn routed_ports_mix_controllers_and_dsu() {
        let mapping = Mapping::new(None, None).unwrap();
        let shell = Shell::default();
        let mut first = PadSample::default();
        first.values[0] = 1.0; // South: GameCube A, Remote A
        let mut second = PadSample::default();
        second.values[1] = 1.0; // East: GameCube B, Remote B
        let pad = |name: &str| {
            Some(ports::Gamepad {
                name: name.into(),
                ..ports::Gamepad::default()
            })
        };
        let mut saved = ports::Ports::default();
        saved.set(
            ports::Port::remote(0),
            ports::Source::Gamepad {
                name: "Second".into(),
                nth: 0,
            },
        );
        saved.set(
            ports::Port::remote(1),
            ports::Source::Dsu { server: 0, slot: 2 },
        );
        saved.set(ports::Port::gamecube(1), ports::Source::Off);
        let routes = vec![ports::DsuRoute {
            server: 0,
            slot: 2,
            target: Some(ports::Port::remote(3)),
            both: false,
            live: true,
        }];
        let live = ports::Live {
            gamepads: vec![pad("First"), pad("Second")],
            keyboard: true,
            dsu: routes.clone(),
            ..ports::Live::default()
        };
        let resolved = ports::resolve(&saved, &live);
        let samples = [Some(first), Some(second)];
        let inputs = std::array::from_fn(|slot| {
            PortInputs::routed(&resolved, slot, |position| samples[position])
        });
        let mut raw = DsuFrameSample::default();
        let mut phone = dsu_remote();
        phone.mapped.rates = [-32.0, -45.0, 21.0];
        raw.remotes[3] = Some(phone);
        let frame = route_dsu(&raw, &resolved, [false; 4]);
        assert!(frame.remotes[1].is_some() && frame.remotes[3].is_none());
        assert_eq!(frame.remotes[1].unwrap().mapped.rates, [0.0; 3]);
        // Slot 3 was aimed at Remote 4 and is now playing Remote 2. Only the latter's
        // MotionPlus selection can enable its rates.
        let other = route_dsu(&raw, &resolved, [false, false, false, true]);
        assert_eq!(other, frame);
        let selected = route_dsu(&raw, &resolved, [false, true, false, false]);
        assert_eq!(selected.remotes[1], raw.remotes[3]);
        assert!(selected.remotes[3].is_none());
        let players = sample_routed_players(
            &mapping,
            &shell,
            inputs,
            &frame,
            &mut Default::default(),
            0.0,
            None,
            None,
        );
        let one = players[0].unwrap();
        assert_eq!(
            one.controller.buttons & 3,
            1,
            "GameCube 1 is the first pad (A)"
        );
        assert_eq!(
            one.remote_buttons.0,
            remote::Buttons::B,
            "Remote 1 is the second"
        );
        let two = players[1].unwrap();
        assert!(
            two.dsu_owns_remote && !two.has_controller,
            "GameCube 2 is off"
        );
        // The controllers left over take the next Auto ports: the first pad plays Remote 3
        // and the second GameCube 3 (GameCube 2 is off); player 4 has nothing.
        let three = players[2].unwrap();
        assert_eq!(three.remote_buttons.0, remote::Buttons::A);
        assert_eq!(three.controller.buttons & 3, 2);
        assert!(players[3].is_none());
        assert_eq!(
            routed_dsu_extensions(
                &saved,
                [None, None, None, Some(remote::ExtensionKind::Classic)],
                &routes
            ),
            [None, Some(remote::ExtensionKind::Classic), None, None]
        );
    }

    #[test]
    fn dsu_replaces_only_its_assigned_targets_and_preserves_keyboard_and_slots() {
        let mapping = Mapping::new(None, None).unwrap();
        let mut shell = Shell::default();
        for (code, key) in [(KeyCode::KeyX, "x"), (KeyCode::KeyD, "d")] {
            shell.keys.insert(PhysicalKey::Code(code), key.into());
        }
        let mut first = PadSample::default();
        first.values[2] = 1.0; // X
        first.values[13] = 1.0; // Left stick Y
        let mut second = PadSample::default();
        second.values[3] = 1.0; // Y
        let pads = [Some(first), Some(second), None, None];
        let mut frame = DsuFrameSample::default();
        frame.gamecube[0] = Some(DsuGameCubeSample {
            mapped: MappedGameCube {
                buttons: 1,
                main_stick: [0.25, -0.5],
                ..MappedGameCube::default()
            },
        });
        let sample = |frame: &DsuFrameSample| {
            sample_players(
                &mapping,
                &shell,
                pads,
                frame,
                &mut Default::default(),
                0.0,
                None,
                None,
            )
        };

        let local = sample(&DsuFrameSample::default());
        let gc_owned = sample(&frame);
        let first_gc = gc_owned[0].unwrap();
        assert_eq!(first_gc.controller.buttons, 1 | (1 << 1));
        assert_eq!(first_gc.controller.stick, [255, 64]);
        assert_eq!(first_gc.remote_buttons, local[0].unwrap().remote_buttons);
        assert_eq!(gc_owned[1..], local[1..]);

        frame.gamecube[0] = None;
        frame.remotes[0] = Some(dsu_remote());
        let wii_owned = sample(&frame);
        let first_wii = wii_owned[0].unwrap();
        assert_eq!(first_wii.controller, local[0].unwrap().controller);
        assert_eq!(
            first_wii.remote_buttons.0,
            remote::Buttons::A | remote::Buttons::B
        );
        assert_eq!(first_wii.extension.stick, [1.0, -0.5]);
        assert_eq!(wii_owned[1..], local[1..]);
    }

    #[test]
    fn dsu_motion_and_pointer_override_locals_independently_and_expire() {
        let mapping = Mapping::new(None, None).unwrap();
        let mut shell = Shell::default();
        shell
            .keys
            .insert(PhysicalKey::Code(KeyCode::KeyX), "x".into());
        let mut pad = PadSample::default();
        pad.values[2] = 1.0; // X
        pad.motion = GamepadMotion {
            has_acceleration: true,
            acceleration: [0.5, 0.25, -0.75],
            ..GamepadMotion::default()
        };
        let mut host = DesktopHost(Default::default(), Default::default(), None, None);
        let mut sample = |field, remote| {
            let frame = DsuFrameSample {
                remotes: [remote, None, None, None],
                ..Default::default()
            };
            let players = sample_players(
                &mapping,
                &shell,
                [Some(pad), None, None, None],
                &frame,
                &mut Default::default(),
                0.0,
                None,
                None,
            );
            host.0.borrow_mut().update_input(&UiInput {
                players,
                pointer: Some([0.25, 0.75]),
                mouse_buttons: remote::Buttons::PLUS,
                ..UiInput::default()
            });
            host.remote(0, field, 0).unwrap()
        };
        let local = sample(0, None);
        let mut dsu = dsu_remote();
        let active = sample(1, Some(dsu));
        assert_eq!(active.buttons.0, remote::Buttons::A | remote::Buttons::B);
        assert_eq!(active.acceleration, dsu.mapped.acceleration.unwrap());
        assert_eq!(active.pointer, remote::Pointer::picture([0.125, 0.75]));

        dsu.mapped.acceleration = None;
        dsu.pointer = None;
        let no_point = sample(2, Some(dsu));
        assert_eq!(no_point.pointer, None);
        assert_eq!(no_point.acceleration, local.acceleration);
        assert_eq!(no_point.buttons, active.buttons);

        dsu.owns_pointer = false;
        let pointer_off = sample(3, Some(dsu));
        assert_eq!(
            pointer_off.buttons.0,
            active.buttons.0 | remote::Buttons::PLUS
        );
        assert_eq!(pointer_off.pointer, local.pointer);
        assert_eq!(sample(4, None), local);
    }

    #[test]
    fn dsu_calibration_gate_releases_core_and_extension_buttons() {
        let mapping = Mapping::new(None, None).unwrap();
        let mut frame = DsuFrameSample::default();
        let mut held = dsu_remote();
        held.mapped.classic_buttons = remote::ClassicButtons::A;
        let mut gates = Default::default();
        let sample = |frame: &DsuFrameSample, gates: &mut [ButtonGate; 3], blocked| {
            sample_players(
                &mapping,
                &Shell::default(),
                [None; SLOTS],
                frame,
                &mut Default::default(),
                0.0,
                None,
                Some((gates, blocked)),
            )[0]
            .unwrap()
        };
        frame.remotes[0] = Some(held);
        for blocked in [true, false] {
            let gated = sample(&frame, &mut gates, blocked);
            assert_eq!(gated.remote_buttons.0, 0);
            assert_eq!(gated.extension.nunchuk_buttons, 0);
            assert_eq!(gated.extension.classic_buttons, 0);
            assert_eq!(gated.dsu_pointer, Some(held.pointer));
        }
        frame.remotes[0] = None;
        sample(&frame, &mut gates, false);
        frame.remotes[0] = Some(held);
        let pressed = sample(&frame, &mut gates, false);
        assert_eq!(pressed.remote_buttons.0, held.mapped.buttons);
        assert_eq!(
            pressed.extension.nunchuk_buttons,
            held.mapped.nunchuk_buttons
        );
        assert_eq!(
            pressed.extension.classic_buttons,
            held.mapped.classic_buttons
        );
    }

    #[test]
    fn real_remote_overrides_dsu_and_rumble_tracks_the_owning_source() {
        use remote::ExtensionKind::{Classic, Nunchuk};
        let mut host = DesktopHost(Default::default(), Default::default(), None, None);
        let mut input = UiInput::default();
        host.rumble(0, 1);
        assert_eq!(host.0.borrow_mut().rumble[0].take(), Some(true));
        input.players[0] = Some(Player {
            remote_buttons: remote::Buttons(remote::Buttons::A),
            dsu_owns_gc: true,
            dsu_owns_remote: true,
            ..Player::default()
        });
        input.dsu_extensions[0] = Some(Nunchuk);
        let fallback = super::super::RemoteExtension {
            kind: Classic,
            motion_plus: true,
            ..Default::default()
        };
        assert_eq!(input.remote_topology(0, fallback), (Nunchuk, true));
        host.0.borrow_mut().update_input(&input);
        assert_eq!(host.0.borrow_mut().rumble[0].take(), Some(false));
        assert_eq!(host.remote(0, 0, 0).unwrap().buttons.0, remote::Buttons::A);
        host.rumble(0, 1);
        host.remote_output(0, 1, true);
        assert_eq!(host.0.borrow_mut().rumble[0].take(), None);

        let real = remote::Input {
            buttons: remote::Buttons(remote::Buttons::TWO),
            extension: remote::ExtensionInput {
                rates: [1.0, 2.0, 3.0],
                ..Default::default()
            },
            ..Default::default()
        };
        input.real_remotes[0] = Some(real);
        input.real_topology[0] = Some((Classic, false));
        assert_eq!(input.remote_topology(0, fallback), (Classic, false));
        input.real_topology[0] = Some((Classic, true));
        assert_eq!(input.remote_topology(0, fallback), (Classic, true));
        host.0.borrow_mut().update_input(&input);
        host.remote_output(0, 2, true);
        assert_eq!(host.remote(0, 1, 0), Some(real));
        assert_eq!(host.0.borrow().remote_output[0], Some((2, true)));
        assert_eq!(host.0.borrow_mut().rumble[0].take(), None);

        host.0.borrow_mut().update_input(&UiInput::default());
        assert_eq!(host.0.borrow_mut().rumble[0].take(), Some(true));
    }

    #[test]
    fn dsu_picture_and_extension_replay_as_the_same_remote_reports() {
        use remote::ExtensionKind::{Classic, None as NoExtension};
        let mut recorder = InputRecorder::in_memory();
        recorder.boot_extensions([NoExtension; 4]);
        let recorder = Rc::new(RefCell::new(recorder));
        let mut host = DesktopHost(
            Default::default(),
            Default::default(),
            None,
            Some(recorder.clone()),
        );
        let mapping = Mapping::new(None, None).unwrap();
        let mut dsu = dsu_remote();
        let mut live = Vec::new();
        for (field, extension) in [(0, NoExtension), (1, dsu.extension), (2, Classic)] {
            if extension == Classic {
                dsu.extension = Classic;
                dsu.mapped.buttons = remote::Buttons::HOME;
                dsu.mapped.nunchuk_stick = [0.0; 2];
                dsu.mapped.nunchuk_buttons = 0;
                dsu.mapped.classic_buttons = remote::ClassicButtons::X;
                dsu.pointer = None;
            }
            let frame = DsuFrameSample {
                remotes: [(field != 0).then_some(dsu), None, None, None],
                ..Default::default()
            };
            let mut display = host.0.borrow_mut();
            display.players = sample_players(
                &mapping,
                &Shell::default(),
                [None; SLOTS],
                &frame,
                &mut Default::default(),
                0.0,
                None,
                None,
            );
            let input = UiInput {
                dsu_extensions: [
                    frame.remotes[0].map(|remote| remote.extension),
                    None,
                    None,
                    None,
                ],
                ..UiInput::default()
            };
            let boot = super::super::RemoteExtension {
                kind: NoExtension,
                motion_plus: false,
                ..Default::default()
            };
            display.pending_extensions[0] = Some(input.remote_topology(0, boot));
            drop(display);
            live.push((extension, host.remote(0, field, 0).unwrap()));
        }
        let text = recorder.borrow().to_script();
        assert!(text.contains("1 remote-extension 1 nunchuk\n"));
        assert!(text.contains("2 remote-extension 1 classic\n"));
        assert!(text.contains(" picture"));
        let script = super::super::capture::parse_script(&text).unwrap();
        let mut args = Arguments::default();
        script.apply_extensions(&mut args);
        let mut replay = (0..3).map(|field| {
            let kind = script
                .remote_extension(0, field)
                .unwrap_or(args.remote_extensions[0].kind);
            (kind, script.remote(0, field).unwrap())
        });
        assert!(replay.clone().eq(live.iter().copied()));
        let reports =
            |samples: &mut dyn Iterator<Item = (remote::ExtensionKind, remote::Input)>| {
                use alchemii_real_remote::output;
                let mut emulated = remote::Remote::new();
                emulated.output(&output::ir_enable_1(true, false));
                emulated.output(&output::ir_enable_2(true, false));
                emulated.output(&output::write_register([0xB0, 0, 0x33], &[1], false));
                emulated.output(&output::mode_report(true, 0x37, false));
                samples
                    .flat_map(|(kind, input)| {
                        emulated.plug_extension(kind, false);
                        emulated.set_input(input);
                        std::iter::from_fn(|| emulated.poll())
                            .take(8)
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            };
        let live_reports = reports(&mut live.into_iter());
        assert!(!live_reports.is_empty());
        assert_eq!(live_reports, reports(&mut replay));
    }

    #[test]
    fn transport_lines_reach_stdout_only_with_log_transport() {
        for log_transport in [false, true] {
            let display = Rc::new(RefCell::new(Display {
                transport: Some(VecDeque::new()),
                log_transport,
                ..Display::default()
            }));
            let mut host = DesktopHost(display.clone(), Default::default(), None, None);
            for i in 0..300 {
                host.transport_log(&format!("transport {i}"));
            }
            host.log("guest line");
            let display = display.borrow();
            // The report's ring is the same either way.
            let ring = display.transport.as_ref().unwrap();
            assert_eq!(ring.len(), 256);
            assert_eq!(ring.front().unwrap(), "transport 44");
            assert_eq!(ring.back().unwrap(), "transport 299");
            let mut expected: Vec<String> = if log_transport {
                (0..300).map(|i| format!("transport {i}")).collect()
            } else {
                Vec::new()
            };
            expected.push("guest line".into());
            assert_eq!(display.log, expected);
        }
    }

    #[test]
    fn pacing_wait_is_bounded_by_guest_time_and_future_fields() {
        let start = Instant::now();
        let anchor = PacingAnchor {
            wall: start,
            cycle: 100,
        };
        let current = |wall, cycle| PacingAnchor { wall, cycle };
        let ms = Duration::from_millis;
        assert_eq!(anchor.wait(current(start, 130), None, 1_000), ms(10));
        assert_eq!(anchor.wait(current(start, 130), Some(107), 1_000), ms(7));
        assert_eq!(
            anchor.wait(current(start + ms(7), 130), Some(107), 1_000),
            ms(10)
        );
        assert_eq!(anchor.wait(current(start, 104), None, 1_000), ms(4));
        assert_eq!(
            anchor.wait(current(start + ms(40), 130), None, 1_000),
            Duration::ZERO
        );
        assert_eq!(anchor.behind(current(start + ms(40), 130), 1_000), ms(10));
        assert_eq!(anchor.behind(current(start + ms(20), 130), 1_000), ms(0));
    }

    #[test]
    fn calibration_buttons_require_release_without_changing_gamecube_input() {
        use winit::keyboard::KeyCode;
        let mapping = Mapping::new(None, None).unwrap();
        let mut shell = Shell::default();
        let mut remote_gates = [ButtonGate::default(), ButtonGate::default()];
        let mut mouse_gate = ButtonGate::default();
        let key = PhysicalKey::Code(KeyCode::KeyX);
        let mut mouse_buttons;

        shell.keys.insert(key, "x".into());
        mouse_buttons = remote::Buttons::A;
        let sampling = mapping.sample(Some(&shell), None, Some((&mut remote_gates, true)));
        assert_eq!(sampling.controller.buttons, 1 << 1);
        assert_eq!(sampling.remote_buttons.0, 0);
        assert_eq!(sampling.extension.classic_buttons, 0);
        assert_eq!(mouse_gate.allow(mouse_buttons, true), 0);

        let after = mapping.sample(Some(&shell), None, Some((&mut remote_gates, false)));
        assert_eq!(after.controller, sampling.controller);
        assert_eq!(after.remote_buttons.0, 0);
        assert_eq!(mouse_gate.allow(mouse_buttons, false), 0);
        shell.keys.remove(&key);
        mouse_buttons = 0;
        assert_eq!(
            mapping
                .sample(Some(&shell), None, Some((&mut remote_gates, false)))
                .remote_buttons
                .0,
            0
        );
        assert_eq!(mouse_gate.allow(mouse_buttons, false), 0);
        shell.keys.insert(key, "x".into());
        mouse_buttons = remote::Buttons::A;
        assert_eq!(
            mapping
                .sample(Some(&shell), None, Some((&mut remote_gates, false)))
                .remote_buttons
                .0,
            remote::Buttons::B
        );
        assert_eq!(mouse_gate.allow(mouse_buttons, false), remote::Buttons::A);
    }

    #[test]
    fn calibration_preferences_roundtrip_outside_explicit_config() {
        use serde_json::json;
        let root =
            std::env::temp_dir().join(format!("alchemii-pointer-settings-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let preferences = root.join("settings.json");
        let explicit = root.join("config.json");
        let alternate = root.join("alternate.json");
        let config = br#"{"volume":0.5,"storage":"other"}"#;
        let other_config = br#"{"volume":0.75,"pointer_calibrations":[{"centre_x":123}]}"#;
        std::fs::write(&explicit, config).unwrap();
        std::fs::write(&alternate, other_config).unwrap();
        for path in [&explicit, &alternate] {
            super::super::Settings::load(path).unwrap();
        }
        assert_eq!(read_preferences(&preferences).unwrap(), json!({}));
        let row = json!([{"centre_x":544.8,"span_x":328,"centre_y":259.2,"span_y":328}]);
        assert_eq!(
            edit_preferences(&preferences, &|_| row.clone()).unwrap(),
            row
        );
        let mut settings = read_preferences(&preferences).unwrap();
        assert_eq!(settings[calibration::STORAGE_KEY], row);
        settings["unknown"] = json!({"keep": [1, 2, 3]});
        super::super::write_host_file(&preferences, &serde_json::to_vec(&settings).unwrap())
            .unwrap();
        edit_preferences(&preferences, &|_| json!([])).unwrap();
        assert_eq!(
            read_preferences(&preferences).unwrap(),
            json!({"unknown":{"keep":[1,2,3]},"pointer_calibrations":[]})
        );
        assert_eq!(std::fs::read(&explicit).unwrap(), config);
        assert_eq!(std::fs::read(&alternate).unwrap(), other_config);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn desktop_remote_uses_the_mapped_buttons_and_pointer() {
        let host = DesktopHost(Default::default(), Default::default(), None, None);
        host.0.borrow_mut().players[0] = Some(Player {
            remote_buttons: remote_buttons(0x0fff),
            controller: Controller {
                buttons: 0x0fff,
                ..Controller::default()
            },
            ..Player::default()
        });
        host.0.borrow_mut().pointer = Some([0.25, 0.75]);
        let mut host = host;
        let input = host.remote(0, 0, 0).unwrap();
        assert_eq!(input.buttons.0, 0x1f9f);
        assert_eq!(input.pointer, remote::Pointer::picture([0.25, 0.75]));
        assert_eq!(
            remote_buttons(1 << 2 | 1 << 4 | 1 << 9).0,
            remote::Buttons::ONE | remote::Buttons::PLUS | remote::Buttons::HOME
        );
        assert!(host.remote(1, 0, 0).is_none());
    }

    #[test]
    fn real_remote_replaces_default_mapping_and_disconnect_restores_it() {
        let mut host = DesktopHost(Default::default(), Default::default(), None, None);
        host.0.borrow_mut().players[0] = Some(Player {
            remote_buttons: remote_buttons(1),
            controller: Controller {
                buttons: 1, // A on default mapping
                ..Controller::default()
            },
            ..Player::default()
        });
        let real = remote::Input {
            buttons: remote::Buttons(remote::Buttons::TWO),
            pointer: Some(remote::Pointer::Plain([0.8, 0.2])),
            ..Default::default()
        };
        host.0.borrow_mut().real_remotes[0] = Some(real);
        host.0.borrow_mut().real_remotes[1] = Some(real);

        // Field 0: real remotes active in slots 0 and 1.
        assert_eq!(host.remote(0, 0, 0), Some(real));
        assert_eq!(host.remote(1, 0, 0), Some(real));
        assert_eq!(host.remote(2, 0, 0), None);

        // Field 1: both disconnect -> slot 0 returns to default mapping, slot 1 returns to absent.
        host.0.borrow_mut().real_remotes = [None; 4];
        let fallback = host.remote(0, 1, 0).unwrap();
        assert_eq!(fallback.buttons.0, remote::Buttons::A);
        assert_eq!(host.remote(1, 1, 0), None);
    }

    #[test]
    fn nothing_stands_in_for_a_remote_with_its_own_accessory() {
        let mut host = DesktopHost(Default::default(), Default::default(), None, None);
        let key = Player {
            remote_buttons: remote::Buttons(remote::Buttons::A),
            ..Player::default()
        };
        let real = remote::Input {
            buttons: remote::Buttons(remote::Buttons::B),
            ..remote::Input::default()
        };
        let accessory = remote::Accessory::new();
        let mut input = UiInput::default();
        input.players[0] = Some(key);
        input.real_remotes[0] = Some(real);
        input.own_accessories[0] = true;
        input.accessories[0] = Some(accessory.clone());
        host.0.borrow_mut().update_input(&input);
        assert_eq!(host.remote(0, 0, 0), Some(real));
        assert_eq!(host.remote_accessory(0), Some(accessory.clone()));
        assert_eq!(
            input.remote_topology(0, Default::default()),
            (remote::ExtensionKind::None, false)
        );

        // Both change together, at a field.
        input.accessories[0] = None;
        host.0.borrow_mut().update_input(&input);
        assert_eq!(host.remote_accessory(0), Some(accessory));
        assert_eq!(host.remote(0, 1, 0), None);
        assert_eq!(host.remote_accessory(0), None);
        input.real_remotes[0] = None;
        host.0.borrow_mut().update_input(&input);
        assert_eq!(host.remote(0, 2, 0), None);
        host.remote_output(0, 1, true);
        assert_eq!(host.0.borrow().rumble[0], None);

        input.own_accessories[0] = false;
        host.0.borrow_mut().update_input(&input);
        assert_eq!(host.remote(0, 3, 0).unwrap().buttons, key.remote_buttons);
    }

    #[test]
    fn a_recording_leaves_saved_own_accessories_off_and_refuses_asked_ones() {
        let one = [false, true, false, false];
        let mut saved = one;
        assert_eq!(recording_accessories(&mut saved, [false; 4]), Ok(true));
        assert_eq!(saved, [false; 4]);
        assert_eq!(recording_accessories(&mut saved, [false; 4]), Ok(false));
        assert!(recording_accessories(&mut saved, one).is_err());
    }

    #[test]
    fn an_own_accessory_stays_wanted_until_another_source_is_picked() {
        let resolve = |saved: &ports::Ports, real: bool| {
            let live = ports::Live {
                keyboard: true,
                real_remotes: [real, false, false, false],
                ..Default::default()
            };
            ports::resolve(saved, &live)
        };
        let mut saved = ports::Ports::default();
        saved.own_accessory[0] = true;
        let given = [false; 4];
        let on = [true, false, false, false];
        let step = |before, saved: &ports::Ports, real| {
            own_accessories(before, saved, given, &resolve(saved, real))
        };
        assert_eq!(step([false; 4], &saved, false), [false; 4]);
        assert_eq!(step([false; 4], &saved, true), on);
        assert_eq!(step(on, &saved, false), on);
        saved.remote[0] = ports::Source::Keyboard;
        assert_eq!(step(on, &saved, false), [false; 4]);
        saved.remote[0] = ports::Source::Auto;
        saved.own_accessory[0] = false;
        assert_eq!(step(on, &saved, true), [false; 4]);
        let given = own_accessories([false; 4], &saved, on, &resolve(&saved, true));
        assert_eq!(given, on);
    }

    #[test]
    fn second_controller_drives_port_and_remote_two_and_rumbles_its_own_slot() {
        let mut host = DesktopHost(Default::default(), Default::default(), None, None);
        let second = Player {
            remote_buttons: remote_buttons(1 << 1),
            controller: Controller {
                buttons: 1 << 1, // B
                ..Controller::default()
            },
            acceleration: [0.5, 0.0, 0.8],
            ..Player::default()
        };
        host.0.borrow_mut().players[1] = Some(second);
        host.0.borrow_mut().pointer = Some([0.5, 0.5]);
        assert_eq!(host.controller(1, 0, 0), Some(second.controller));
        assert_eq!(host.controller(2, 0, 0), None);
        let remote = host.remote(1, 0, 0).unwrap();
        assert_eq!(remote.buttons.0, remote::Buttons::B);
        assert_eq!(remote.acceleration, [0.5, 0.0, 0.8]);
        assert_eq!(remote.pointer, None, "the mouse points with remote 1 only");
        host.rumble(1, 1);
        host.remote_output(2, 0b0100, true);
        assert_eq!(host.0.borrow().rumble, [None, Some(true), Some(true), None]);
        host.remote_output(1, 0b0010, false);
        assert_eq!(host.0.borrow().rumble[1], Some(false));
        host.rumble(1, 1);
        assert_eq!(host.0.borrow().rumble[1], Some(true));
        host.rumble(1, 2);
        assert_eq!(host.0.borrow().rumble[1], Some(false));
    }
}
