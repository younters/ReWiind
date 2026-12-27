//! The controller settings model: the binding names the session maps
//! (`desktop::window::Mapping`), their defaults, and the configuration file's controller keys
//! (`keyboard`, `controller`, `controller_ports` (spec 06d, which replaced `controller_slots`),
//! `real_remotes`, `remote_orientation`, `swing_strength`,
//! `automatic_pointer_calibration`, `home_button`). The Rune settings pages edit them on
//! the desktop and, where the page supports them, in the browser.

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The GameCube controller's buttons, in the session's bit order.
pub const BUTTONS: [&str; 12] = [
    "a", "b", "x", "y", "start", "left", "right", "down", "up", "z", "r", "l",
];
/// Stick directions on keys.
pub const MOVEMENT: [&str; 8] = [
    "stick_left",
    "stick_right",
    "stick_down",
    "stick_up",
    "c_left",
    "c_right",
    "c_down",
    "c_up",
];
/// Remote motion on keys; the last one recentres the DSU pointer.
pub const MOTION_KEYS: [&str; 4] = ["shake", "tilt_left", "tilt_right", "recenter_dsu_pointer"];
/// Analog destinations a gamepad axis drives.
pub const AXES: [&str; 8] = [
    "stick_x",
    "stick_y",
    "c_x",
    "c_y",
    "left_trigger",
    "right_trigger",
    "analog_a",
    "analog_b",
];
/// Gamepad destinations beyond the buttons and axes.
pub const PAD_EXTRA_DEST: [&str; 1] = ["shake"];
/// Gamepad inputs, in SDL's names.
pub const PAD: [&str; 18] = [
    "a",
    "b",
    "x",
    "y",
    "menu",
    "left",
    "right",
    "down",
    "up",
    "right_shoulder",
    "right_trigger",
    "left_trigger",
    "left_x",
    "left_y",
    "right_x",
    "right_y",
    "left_shoulder",
    "left_stick",
];
/// The keys for `BUTTONS`, `MOVEMENT` and `MOTION_KEYS`, in that order.
pub const DEFAULT_KEYS: [&str; 24] = [
    "z", "x", "c", "v", "return", "left", "right", "down", "up", "g", "e", "w", "a", "d", "s", "f",
    "j", "l", "k", "i", "tab", ",", ".", "f8",
];
/// The swing keys (spec 06 §7.2): the Remote, and the Nunchuk while one is plugged.
pub const SWING: [&str; 2] = ["swing", "swing_nunchuk"];
pub const DEFAULT_SWING: [&str; 2] = ["space", "shift_left"];
/// The `PAD` index for each of `BUTTONS`, `AXES` and `PAD_EXTRA_DEST`, in that order.
pub const DEFAULT_PAD: [usize; 21] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 11, 10, 0, 1, 17,
];
/// The swing strength range (the configuration file's `swing_strength`).
pub const SWING_STRENGTHS: [f64; 7] = [0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0];

/// Keyboard destinations with their default keys, in the session's order.
pub fn key_destinations() -> impl Iterator<Item = (&'static str, &'static str)> {
    BUTTONS
        .iter()
        .chain(&MOVEMENT)
        .chain(&MOTION_KEYS)
        .copied()
        .zip(DEFAULT_KEYS)
        .chain(SWING.into_iter().zip(DEFAULT_SWING))
}

/// Gamepad destinations with their default inputs, in the session's order.
pub fn pad_destinations() -> impl Iterator<Item = (&'static str, &'static str)> {
    BUTTONS
        .iter()
        .chain(&AXES)
        .chain(&PAD_EXTRA_DEST)
        .copied()
        .zip(DEFAULT_PAD.map(|index| PAD[index]))
}

/// A destination's name for people.
pub fn destination_label(destination: &str) -> &'static str {
    match destination {
        "a" => "A",
        "b" => "B",
        "x" => "X",
        "y" => "Y",
        "start" => "Start",
        "left" => "D-pad left",
        "right" => "D-pad right",
        "down" => "D-pad down",
        "up" => "D-pad up",
        "z" => "Z",
        "r" => "R",
        "l" => "L",
        "stick_left" => "Stick left",
        "stick_right" => "Stick right",
        "stick_down" => "Stick down",
        "stick_up" => "Stick up",
        "c_left" => "C-stick left",
        "c_right" => "C-stick right",
        "c_down" => "C-stick down",
        "c_up" => "C-stick up",
        "shake" => "Shake",
        "tilt_left" => "Tilt left",
        "tilt_right" => "Tilt right",
        "recenter_dsu_pointer" => "Recenter DSU pointer",
        "stick_x" => "Stick across",
        "stick_y" => "Stick up and down",
        "c_x" => "C-stick across",
        "c_y" => "C-stick up and down",
        "left_trigger" => "L analog",
        "right_trigger" => "R analog",
        "analog_a" => "A analog",
        "analog_b" => "B analog",
        "swing" => "Swing",
        "swing_nunchuk" => "Swing Nunchuk",
        _ => "?",
    }
}

/// A gamepad input's name for people.
pub fn pad_label(input: &str) -> &'static str {
    match input {
        "a" => "A (south)",
        "b" => "B (east)",
        "x" => "X (west)",
        "y" => "Y (north)",
        "menu" => "Menu",
        "left" => "D-pad left",
        "right" => "D-pad right",
        "down" => "D-pad down",
        "up" => "D-pad up",
        "right_shoulder" => "Right shoulder",
        "right_trigger" => "Right trigger",
        "left_trigger" => "Left trigger",
        "left_x" => "Left stick across",
        "left_y" => "Left stick up and down",
        "right_x" => "Right stick across",
        "right_y" => "Right stick up and down",
        "left_shoulder" => "Left shoulder",
        "left_stick" => "Left stick press",
        _ => "?",
    }
}

/// A key name (the session's lower-case names) for people.
pub fn key_label(key: &str) -> String {
    match key {
        "return" => "Return".into(),
        "space" => "Space".into(),
        "tab" => "Tab".into(),
        "shift_left" => "Left shift".into(),
        "shift_right" => "Right shift".into(),
        "left" => "←".into(),
        "right" => "→".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        key if key.chars().count() == 1 => key.to_uppercase(),
        key => {
            let mut name = key.replace('_', " ");
            if let Some(first) = name.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            name
        }
    }
}

/// Real Remotes are held upright (pointing at the screen) or sideways.
pub const ORIENTATIONS: [(&str, &str); 2] = [("upright", "Upright"), ("sideways", "Sideways")];

/// The controller settings as the pages edit them. The bindings hold every destination, so
/// a page can show each one; [`Controls::write`] stores only those that differ from the
/// defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct Controls {
    pub real_remotes: bool,
    /// Give a short HOME press to a running Wii title.
    pub guest_home: bool,
    /// `upright` or `sideways`.
    pub remote_orientation: String,
    pub swing_strength: f64,
    /// Keyboard destination → key.
    pub keyboard: BTreeMap<String, String>,
    /// Gamepad destination → input.
    pub controller: BTreeMap<String, String>,
    /// Which source plays each Wii Remote and GameCube port (spec 06d).
    pub ports: crate::ports::Ports,
}

impl Default for Controls {
    fn default() -> Self {
        Controls::read(&json!({}))
    }
}

impl Controls {
    /// Reads the configuration file's controller keys; missing ones are the defaults.
    pub fn read(config: &Value) -> Self {
        let map = |name: &str, defaults: &mut dyn Iterator<Item = (&str, &str)>| {
            let mut map: BTreeMap<String, String> = defaults
                .map(|(dest, value)| (dest.to_owned(), value.to_owned()))
                .collect();
            if let Some(set) = config.get(name).and_then(Value::as_object) {
                for (dest, value) in set {
                    if let (Some(slot), Some(value)) = (map.get_mut(dest), value.as_str()) {
                        *slot = value.to_lowercase();
                    }
                }
            }
            map
        };
        Controls {
            real_remotes: config["real_remotes"].as_bool().unwrap_or(false),
            guest_home: config["home_button"] == "game",
            remote_orientation: match config["remote_orientation"].as_str() {
                Some("sideways") => "sideways".into(),
                _ => "upright".into(),
            },
            swing_strength: config["swing_strength"]
                .as_f64()
                .filter(|strength| (0.5..=2.0).contains(strength))
                .unwrap_or(1.0),
            keyboard: map("keyboard", &mut key_destinations()),
            controller: map("controller", &mut pad_destinations()),
            ports: crate::ports::Ports::read(config),
        }
    }

    /// Writes the controller keys into the configuration file's object; defaults are left
    /// out, so a later change of default reaches the player.
    pub fn write(&self, config: &mut Map<String, Value>) {
        let mut set = |name: &str, value: Option<Value>| match value {
            Some(value) => {
                config.insert(name.to_owned(), value);
            }
            None => {
                config.remove(name);
            }
        };
        set("real_remotes", self.real_remotes.then_some(json!(true)));
        set("home_button", self.guest_home.then(|| json!("game")));
        set(
            "remote_orientation",
            (self.remote_orientation == "sideways").then(|| json!("sideways")),
        );
        set(
            "swing_strength",
            (self.swing_strength != 1.0).then_some(json!(self.swing_strength)),
        );
        let changed = |map: &BTreeMap<String, String>,
                       defaults: &mut dyn Iterator<Item = (&str, &str)>| {
            let changed: Map<String, Value> = defaults
                .filter_map(|(dest, default)| {
                    map.get(dest)
                        .filter(|value| *value != default)
                        .map(|value| (dest.to_owned(), json!(value)))
                })
                .collect();
            (!changed.is_empty()).then_some(Value::Object(changed))
        };
        set("keyboard", changed(&self.keyboard, &mut key_destinations()));
        set(
            "controller",
            changed(&self.controller, &mut pad_destinations()),
        );
        self.ports.write(config);
        // The DSU server older versions had; its settings go with the next save.
        config.remove("dsu_server");
    }

    /// The destinations bound to `key` beside `destination`, for the clash note.
    pub fn key_clashes(&self, destination: &str) -> Vec<&'static str> {
        let Some(key) = self.keyboard.get(destination) else {
            return Vec::new();
        };
        key_destinations()
            .filter(|(dest, _)| *dest != destination && self.keyboard.get(*dest) == Some(key))
            .map(|(dest, _)| destination_label(dest))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_only_what_differs_from_the_defaults() {
        let config = json!({
            "keyboard": {"a": "Space", "b": "x"},
            "controller": {"shake": "left_shoulder"},
            "controller_slots": ["", "Pad"],
            "dsu_server": {"enabled": true, "lan": true},
            "swing_strength": 1.5,
            "remote_orientation": "sideways",
            "real_remotes": true,
        });
        let controls = Controls::read(&config);
        assert_eq!(controls.keyboard["a"], "space");
        assert_eq!(controls.keyboard["swing"], "space");
        assert_eq!(controls.controller["stick_x"], "left_x");
        let mut written = Map::new();
        written.insert("volume".into(), json!(0.5));
        controls.write(&mut written);
        assert_eq!(
            Value::Object(written),
            json!({
                "volume": 0.5,
                "keyboard": {"a": "space"},
                "controller": {"shake": "left_shoulder"},
                "controller_ports": {
                    "remote": ["auto", {"gamepad": "Pad"}, "auto", "auto"],
                    "gamecube": ["auto", {"gamepad": "Pad"}, "auto", "auto"],
                },
                "swing_strength": 1.5,
                "remote_orientation": "sideways",
                "real_remotes": true,
            })
        );
        let mut cleared = Map::new();
        Controls::default().write(&mut cleared);
        assert!(cleared.is_empty());
    }
}
