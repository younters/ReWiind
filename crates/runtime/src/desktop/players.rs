//! What each Wii Remote of a game remembers (spec 06d §3): whether its Nunchuk was plugged in
//! and how a phone was held. Saved per game in the per-user settings file; and the rule that
//! plugs an automatic Nunchuk in when the player first uses one.

use super::{dsu::DsuPose, preferences};
use alchemii_dsu::mapping::{NUNCHUK_C, NUNCHUK_Z};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

/// `{ "<game ID>": [player 1, …, player 4] }`.
const KEY: &str = "players_by_game";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Remembered {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub nunchuk: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pose: Option<DsuPose>,
}

/// Anything missing or unreadable is the default.
pub(super) fn load(path: &Path, game: &str) -> [Remembered; 4] {
    preferences::read(path)
        .ok()
        .and_then(|settings| serde_json::from_value(settings[KEY][game].clone()).ok())
        .unwrap_or_default()
}

pub(super) fn save(path: &Path, game: &str, players: [Remembered; 4]) -> Result<(), String> {
    preferences::edit(path, |settings| {
        if !settings[KEY].is_object() {
            settings[KEY] = json!({});
        }
        settings[KEY][game] = json!(players);
    })
}

/// Watches one bare automatic Remote for the first deliberate Nunchuk input.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct AutoNunchuk {
    /// The controls were seen at rest since play began or resumed, so a stick held through a
    /// menu, or one that drifts, doesn't count.
    armed: bool,
    /// The player unplugged it in HOME: it stays out for this session.
    pub kept_out: bool,
}

impl AutoNunchuk {
    pub fn disarm(&mut self) {
        self.armed = false;
    }

    /// True when `stick` or the C or Z button asks for the Nunchuk. `minus` is the Remote's
    /// own − button: a game controller's left trigger is both − and C, so C counts only
    /// without it.
    pub fn used(&mut self, stick: [f32; 2], buttons: u8, minus: bool) -> bool {
        let deflection = stick[0].abs().max(stick[1].abs());
        if !self.armed {
            self.armed = deflection < 0.25 && buttons == 0;
            return false;
        }
        !self.kept_out
            && (deflection >= 0.5 || buttons & NUNCHUK_Z != 0 || buttons & NUNCHUK_C != 0 && !minus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_deliberate_input_asks_for_the_nunchuk() {
        let mut auto = AutoNunchuk::default();
        // Held since before play began: not until it has been let go.
        assert!(!auto.used([1., 0.], 0, false));
        assert!(!auto.used([1., 0.], 0, false));
        assert!(!auto.used([0.1, 0.], 0, false));
        // Drift isn't deliberate; a push is, and so are Z and C, but not a trigger that
        // also presses −.
        assert!(!auto.used([0.3, 0.2], 0, false));
        assert!(!auto.used([0., 0.], NUNCHUK_C, true));
        assert!(auto.used([0., -0.6], 0, false));
        assert!(auto.used([0., 0.], NUNCHUK_C, false));
        assert!(auto.used([0., 0.], NUNCHUK_Z, true));
        auto.disarm();
        assert!(!auto.used([1., 0.], 0, false));
        assert!(!auto.used([0., 0.], 0, false));
        auto.kept_out = true;
        assert!(!auto.used([1., 0.], 0, false));
    }

    #[test]
    fn each_game_keeps_its_own_players() {
        let dir = std::env::temp_dir().join(format!("alchemii-players-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"volume": 0.5}"#).unwrap();
        assert_eq!(load(&path, "AAAA01"), [Remembered::default(); 4]);
        let mut players = [Remembered::default(); 4];
        players[1] = Remembered {
            nunchuk: true,
            pose: Some(DsuPose::Sideways),
        };
        save(&path, "AAAA01", players).unwrap();
        assert_eq!(load(&path, "AAAA01"), players);
        assert_eq!(load(&path, "BBBB01"), [Remembered::default(); 4]);
        assert_eq!(preferences::read(&path).unwrap()["volume"], 0.5);
        let _ = std::fs::remove_dir_all(dir);
    }
}
