//! Game controllers through SDL3's gamepad layer on every desktop system (spec 09 section 3):
//! buttons, sticks, triggers, rumble, hot-plug, and the gyroscope and accelerometer of
//! controllers that have them, fed to the motion mapping of spec 03f section 5.

mod learn;
use super::motion::GamepadMotion;
use sdl3::{
    event::Event,
    gamepad::{Axis, Button, Gamepad},
    joystick::JoystickId,
    sensor::SensorType,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Set once SDL reports a quit request. SDL turns SIGINT and SIGTERM into that event while
/// its event layer is open, so without this flag Ctrl-C and `kill` would leave the window
/// running.
static QUIT: AtomicBool = AtomicBool::new(false);

/// True once SIGINT or SIGTERM (seen through SDL's quit event) asked the process to stop.
/// Every window loop that polls [`Pads`] ends when this is set.
pub(super) fn quit_requested() -> bool {
    QUIT.load(Ordering::Relaxed)
}

/// Controller inputs in the order the bindings name them (`PAD` in the input mapping):
/// A, B, X, Y, menu, D-pad left, right, down, up, right shoulder, right trigger, left
/// trigger, left stick X and Y, right stick X and Y (up positive), left shoulder, options,
/// home, left stick click.
pub(super) const PAD_VALUES: usize = 20;

/// One controller's state for one sample.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct PadSample {
    pub values: [f32; PAD_VALUES],
    pub motion: GamepadMotion,
}

/// Number of controller slots, one per GameCube port and emulated Wii Remote.
pub(super) const SLOTS: usize = 4;

/// How long one rumble request lasts; it is renewed while the guest keeps the motor on.
const RUMBLE_SPAN: Duration = Duration::from_millis(1000);
const RUMBLE_RENEW: Duration = Duration::from_millis(500);

struct Pad {
    id: JoystickId,
    gamepad: Gamepad,
    name: String,
    guid: String,
    accelerometer: bool,
    gyroscope: bool,
    rumble: Option<Instant>,
}

impl Pad {
    fn sample(&self) -> PadSample {
        let pad = &self.gamepad;
        let button = |button| if pad.button(button) { 1.0 } else { 0.0 };
        let axis = |axis| f32::from(pad.axis(axis)) / 32767.0;
        let stick = |axis| axis_value(pad.axis(axis));
        let values = [
            button(Button::South),
            button(Button::East),
            button(Button::West),
            button(Button::North),
            button(Button::Start),
            button(Button::DPadLeft),
            button(Button::DPadRight),
            button(Button::DPadDown),
            button(Button::DPadUp),
            button(Button::RightShoulder),
            axis(Axis::TriggerRight).clamp(0.0, 1.0),
            axis(Axis::TriggerLeft).clamp(0.0, 1.0),
            stick(Axis::LeftX),
            -stick(Axis::LeftY),
            stick(Axis::RightX),
            -stick(Axis::RightY),
            button(Button::LeftShoulder),
            button(Button::Back),
            button(Button::Guide),
            button(Button::LeftStick),
        ];
        let mut motion = GamepadMotion::default();
        let mut data = [0.0f32; 3];
        if self.accelerometer
            && self
                .gamepad
                .sensor_get_data(SensorType::Accelerometer, &mut data)
                .is_ok()
        {
            motion.has_acceleration = true;
            motion.acceleration = data.map(|value| value / STANDARD_GRAVITY);
        }
        if self.gyroscope
            && self
                .gamepad
                .sensor_get_data(SensorType::Gyroscope, &mut data)
                .is_ok()
        {
            motion.has_rotation_rate = true;
            motion.rotation_rate_rad = data;
        }
        PadSample { values, motion }
    }
}

/// SDL's standard gravity in m/s², which its accelerometers report at rest.
const STANDARD_GRAVITY: f32 = 9.80665;

/// Maps a signed 16-bit stick axis to −1…1, symmetric about zero.
fn axis_value(raw: i16) -> f32 {
    (f32::from(raw) / 32767.0).clamp(-1.0, 1.0)
}

/// Picks the slot for a newly connected controller: the slot its name or GUID is listed for
/// in the settings, if free, else the lowest slot that is neither taken nor reserved for a
/// listed controller, else any free slot.
fn choose_slot(
    taken: [bool; SLOTS],
    preferred: &[String],
    name: &str,
    guid: &str,
) -> Option<usize> {
    if let Some(slot) = preferred
        .iter()
        .take(SLOTS)
        .position(|entry| entry.eq_ignore_ascii_case(name) || entry.eq_ignore_ascii_case(guid))
        && !taken[slot]
    {
        return Some(slot);
    }
    let reserved = |slot: usize| preferred.get(slot).is_some_and(|entry| !entry.is_empty());
    (0..SLOTS)
        .find(|&slot| !taken[slot] && !reserved(slot))
        .or_else(|| (0..SLOTS).find(|&slot| !taken[slot]))
}

/// The connected controllers, each in the slot it took when it connected.
pub(super) struct Pads {
    _sdl: sdl3::Sdl,
    subsystem: sdl3::GamepadSubsystem,
    events: sdl3::EventPump,
    slots: [Option<Pad>; SLOTS],
    preferred: Vec<String>,
    logs: Vec<String>,
    learned: std::collections::BTreeMap<String, String>,
    learner: Option<learn::Learner>,
    message: String,
    /// The controller position each player's rumble goes to (spec 06d: the pad that plays
    /// that player's Remote, else its GameCube port).
    rumble_routes: [Option<usize>; SLOTS],
}

impl Pads {
    /// Starts SDL's gamepad layer on the calling (main) thread. `preferred` lists controller
    /// names or GUIDs for slots 1–4 (the `controller_slots` setting).
    pub fn open(preferred: Vec<String>) -> Result<Self, String> {
        // Real Wii Remotes belong to the remote driver of spec 03f, not to SDL's gamepads.
        sdl3::hint::set("SDL_JOYSTICK_HIDAPI_WII", "0");
        // Controllers keep working while another window has focus, as before.
        sdl3::hint::set("SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", "1");
        let sdl = sdl3::init().map_err(|error| format!("SDL: {error}"))?;
        let subsystem = sdl
            .gamepad()
            .map_err(|error| format!("SDL gamepads: {error}"))?;
        let events = sdl
            .event_pump()
            .map_err(|error| format!("SDL events: {error}"))?;
        let mut pads = Self {
            _sdl: sdl,
            subsystem,
            events,
            slots: std::array::from_fn(|_| None),
            preferred,
            logs: Vec::new(),
            learned: learn::saved(),
            learner: None,
            message: String::new(),
            rumble_routes: std::array::from_fn(Some),
        };
        pads.load_mappings();
        let gamepads = pads.subsystem.gamepads().unwrap_or_default();
        if std::env::var_os("ALCHEMII_PAD_LOG").is_some() {
            let joysticks = pads
                ._sdl
                .joystick()
                .and_then(|joystick| joystick.joysticks())
                .unwrap_or_default();
            pads.logs.push(format!(
                "SDL at start: {} gamepads, {} joysticks",
                gamepads.len(),
                joysticks.len()
            ));
        }
        for id in gamepads {
            pads.connect(id);
        }
        Ok(pads)
    }

    pub fn cancel(&mut self) {
        self.learner = None;
        self.message.clear();
    }
    pub fn is_learning(&self) -> bool {
        self.learner.is_some()
    }

    fn connect(&mut self, id: JoystickId) {
        if self.slots.iter().flatten().any(|pad| pad.id == id) {
            return;
        }
        let gamepad = match self.subsystem.open(id) {
            Ok(gamepad) => gamepad,
            Err(error) => {
                self.logs.push(format!("controller {id}: {error}"));
                return;
            }
        };
        let name = gamepad.name().unwrap_or_else(|| "controller".into());
        let guid = self.subsystem.guid_for_id(id).string();
        let taken = std::array::from_fn(|slot| self.slots[slot].is_some());
        let Some(slot) = choose_slot(taken, &self.preferred, &name, &guid) else {
            self.logs.push(format!(
                "controller {name} ignored: all four slots are taken"
            ));
            return;
        };
        let mut motion = [false; 2];
        for (index, sensor) in [SensorType::Accelerometer, SensorType::Gyroscope]
            .into_iter()
            .enumerate()
        {
            // SAFETY: `gamepad` is open for the duration of the call; the query only reads
            // the sensor list SDL keeps for it.
            let present = unsafe { gamepad.has_sensor(sensor) };
            motion[index] = present && gamepad.sensor_set_enabled(sensor, true).is_ok();
        }
        let _ = gamepad.set_player_index(slot as u16);
        self.logs.push(format!(
            "controller {} connected: {name}{}",
            slot + 1,
            match motion {
                [true, true] => " (gyroscope and accelerometer)",
                [true, false] => " (accelerometer)",
                [false, true] => " (gyroscope)",
                [false, false] => "",
            }
        ));
        self.slots[slot] = Some(Pad {
            id,
            gamepad,
            name,
            guid,
            accelerometer: motion[0],
            gyroscope: motion[1],
            rumble: None,
        });
    }

    fn disconnect(&mut self, id: JoystickId) {
        for (slot, entry) in self.slots.iter_mut().enumerate() {
            if entry.as_ref().is_some_and(|pad| pad.id == id)
                && let Some(pad) = entry.take()
            {
                self.logs.push(format!(
                    "controller {} disconnected: {}",
                    slot + 1,
                    pad.name
                ));
            }
        }
    }

    /// Handles hot-plug events and refreshes controller state. Call from the main thread.
    pub fn poll(&mut self) {
        let events: Vec<Event> = self.events.poll_iter().collect();
        for event in events {
            match event {
                Event::GamepadAdded { which, .. } => self.connect(which),
                Event::GamepadRemoved { which, .. } => self.disconnect(which),
                Event::Quit { .. } => QUIT.store(true, Ordering::Relaxed),
                Event::GamepadButtonDown { which, button, .. }
                    if std::env::var_os("ALCHEMII_PAD_LOG").is_some() =>
                {
                    self.logs
                        .push(format!("controller {which}: {button:?} down"));
                }
                // A device SDL sees but has no gamepad mapping for can't play; say so.
                Event::JoyDeviceAdded { which, .. } if !self.subsystem.is_gamepad(which) => {
                    let name = self.subsystem.name_for_id(which).unwrap_or_default();
                    let guid = self.subsystem.guid_for_id(which).string();
                    self.logs.push(format!(
                        "controller {name} ({guid}) has no gamepad mapping; it is ignored"
                    ));
                }
                _ => {}
            }
        }
        let now = Instant::now();
        for pad in self.slots.iter_mut().flatten() {
            if let Some(since) = pad.rumble
                && now.duration_since(since) >= RUMBLE_RENEW
            {
                let span = RUMBLE_SPAN.as_millis() as u32;
                let _ = pad.gamepad.set_rumble(0xC000, 0xC000, span);
                pad.rumble = Some(now);
            }
        }
    }

    /// The state of the controller in `slot`, if one is connected there.
    pub fn sample(&self, slot: usize) -> Option<PadSample> {
        self.slots.get(slot)?.as_ref().map(Pad::sample)
    }

    /// Names and GUIDs of the connected controllers, by slot (for the settings).
    #[allow(dead_code)]
    pub fn connected(&self) -> [Option<(String, String)>; SLOTS] {
        std::array::from_fn(|slot| {
            self.slots[slot]
                .as_ref()
                .map(|pad| (pad.name.clone(), pad.guid.clone()))
        })
    }

    /// The connected controllers by position, for the port resolver (spec 06d).
    pub fn devices(&self) -> Vec<Option<alchemii_gui::ports::Gamepad>> {
        self.slots
            .iter()
            .map(|pad| {
                pad.as_ref().map(|pad| alchemii_gui::ports::Gamepad {
                    name: pad.name.clone(),
                    guid: pad.guid.clone(),
                    motion: pad.accelerometer || pad.gyroscope,
                })
            })
            .collect()
    }

    /// Sets which controller position each player's rumble drives; a changed route stops
    /// the motors so none is left running.
    pub fn route_rumble(&mut self, routes: [Option<usize>; SLOTS]) {
        if routes == self.rumble_routes {
            return;
        }
        self.rumble_routes = routes;
        for pad in self.slots.iter_mut().flatten() {
            if pad.rumble.take().is_some() {
                let _ = pad.gamepad.set_rumble(0, 0, 0);
            }
        }
    }

    /// Turns the motor of the controller playing player `slot` on or off, following the
    /// guest's rumble output for that port or remote.
    pub fn rumble(&mut self, slot: usize, on: bool) {
        let Some(position) = self.rumble_routes.get(slot).copied().flatten() else {
            return;
        };
        let Some(pad) = self.slots.get_mut(position).and_then(Option::as_mut) else {
            return;
        };
        if on == pad.rumble.is_some() {
            return;
        }
        let result = if on {
            pad.gamepad
                .set_rumble(0xC000, 0xC000, RUMBLE_SPAN.as_millis() as u32)
        } else {
            pad.gamepad.set_rumble(0, 0, 0)
        };
        pad.rumble = (on && result.is_ok()).then(Instant::now);
    }

    pub fn drain_logs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.logs)
    }
}

impl Drop for Pads {
    fn drop(&mut self) {
        for pad in self.slots.iter_mut().flatten() {
            let _ = pad.gamepad.set_rumble(0, 0, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controllers_take_listed_slots_then_the_lowest_free_one() {
        let none = [false; SLOTS];
        assert_eq!(choose_slot(none, &[], "Pad", "g"), Some(0));
        assert_eq!(
            choose_slot([true, false, true, false], &[], "Pad", "g"),
            Some(1)
        );
        let listed = vec!["".to_string(), "DualSense Wireless Controller".into()];
        assert_eq!(
            choose_slot(none, &listed, "DualSense Wireless Controller", "g"),
            Some(1)
        );
        // Slot 2 is reserved for the listed controller while another connects.
        assert_eq!(
            choose_slot([true, false, false, false], &listed, "Other", "g"),
            Some(2)
        );
        assert_eq!(
            choose_slot(none, &["0300abcd".into()], "Pad", "0300ABCD"),
            Some(0)
        );
        assert_eq!(choose_slot([true; SLOTS], &[], "Pad", "g"), None);
        // A listed controller whose slot is taken falls back to a free one.
        assert_eq!(
            choose_slot(
                [false, true, false, false],
                &listed,
                "DualSense Wireless Controller",
                "g"
            ),
            Some(0)
        );
    }

    #[test]
    fn stick_axes_are_symmetric() {
        assert_eq!(axis_value(i16::MAX), 1.0);
        assert_eq!(axis_value(i16::MIN), -1.0);
        assert_eq!(axis_value(0), 0.0);
    }
}
