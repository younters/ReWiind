//! Teach SDL about an unknown joystick using its raw buttons, hats and axes.
//! Mappings are keyed by GUID and loaded by both the menu and game processes.
use super::Pads;
use sdl3::joystick::{Joystick, JoystickId};
use std::collections::BTreeMap;

const KEY: &str = "gamepad_mappings";
const STEPS: [(&str, &str); 20] = [
    ("a", "Press A"),
    ("b", "Press B"),
    ("x", "Press X"),
    ("y", "Press Y"),
    ("start", "Press Start"),
    ("dpleft", "Press left"),
    ("dpright", "Press right"),
    ("dpdown", "Press down"),
    ("dpup", "Press up"),
    ("rightshoulder", "Press the right shoulder"),
    ("righttrigger", "Pull the right trigger"),
    ("lefttrigger", "Pull the left trigger"),
    ("leftx", "Push the left stick right"),
    ("lefty", "Push the left stick up"),
    ("rightx", "Push the right stick right"),
    ("righty", "Push the right stick up"),
    ("leftshoulder", "Press the left shoulder"),
    ("back", "Press Select"),
    ("guide", "Press HOME"),
    ("leftstick", "Click the left stick"),
];

pub(super) struct Learner {
    joystick: Joystick,
    rest: Vec<i16>,
    index: usize,
    released: bool,
    bindings: String,
}

impl Learner {
    fn sample(&mut self) {
        let Some(&(name, _)) = STEPS.get(self.index) else {
            return;
        };
        let pad = &self.joystick;
        let button = (0..pad.num_buttons())
            .find(|&n| pad.button(n).unwrap_or(false))
            .map(|n| format!("b{n}"));
        let hat = (0..pad.num_hats()).find_map(|n| {
            let value = pad.hat(n).ok()?.to_raw();
            value.is_power_of_two().then(|| format!("h{n}.{value}"))
        });
        let axis = self
            .rest
            .iter()
            .enumerate()
            .filter_map(|(n, &rest)| {
                let delta = i32::from(pad.axis(n as u32).ok()?) - i32::from(rest);
                (delta.abs() > 16000).then_some((n, delta, rest))
            })
            .max_by_key(|(_, delta, _)| delta.abs())
            .map(|(n, delta, rest)| {
                let stick = matches!(name, "leftx" | "lefty" | "rightx" | "righty");
                if stick || rest.unsigned_abs() > 24000 {
                    let invert = (delta < 0) != name.ends_with('y');
                    format!("a{n}{}", if invert { "~" } else { "" })
                } else {
                    format!("{}a{n}", if delta < 0 { "-" } else { "+" })
                }
            });
        if let Some(binding) = button.or(hat).or(axis) {
            if self.released {
                self.bindings.push_str(&format!("{name}:{binding},"));
                self.index += 1;
                self.released = false;
            }
        } else {
            self.released = true;
        }
    }
}

pub(super) fn saved() -> BTreeMap<String, String> {
    crate::desktop::user_setting(KEY)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

impl Pads {
    pub(super) fn load_mappings(&self) {
        for mapping in self.learned.values() {
            let _ = self.subsystem.add_mapping(mapping);
        }
    }

    pub fn unmapped(&self) -> Vec<(u32, String, bool)> {
        self._sdl
            .joystick()
            .and_then(|j| j.joysticks())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|id| {
                let learned = self
                    .learned
                    .contains_key(&self.subsystem.guid_for_id(id).string());
                (learned || !self.subsystem.is_gamepad(id)).then(|| {
                    (
                        id.into(),
                        self.subsystem
                            .name_for_id(id)
                            .unwrap_or_else(|_| "Controller".into()),
                        learned,
                    )
                })
            })
            .collect()
    }

    pub fn learn(&mut self, id: u32) -> Result<(), String> {
        let joystick = self
            ._sdl
            .joystick()
            .map_err(|e| e.to_string())?
            .open(id.into())
            .map_err(|e| e.to_string())?;
        let rest = (0..joystick.num_axes())
            .map(|n| joystick.axis(n).unwrap_or_default())
            .collect();
        self.learner = Some(Learner {
            joystick,
            rest,
            index: 0,
            bindings: String::new(),
            released: false,
        });
        self.message.clear();
        Ok(())
    }

    fn store(&mut self, id: JoystickId, binding: Option<String>) -> Result<(), String> {
        let guid = self.subsystem.guid_for_id(id).string();
        let mut learned = self.learned.clone();
        if let Some(binding) = binding {
            if binding.is_empty() {
                return Err("No inputs selected.".into());
            }
            let mapping = format!("{guid},Alchemii controller,{binding}");
            self.subsystem
                .add_mapping(&mapping)
                .map_err(|e| e.to_string())?;
            learned.insert(guid, mapping);
        } else {
            learned.remove(&guid);
        }
        crate::desktop::save_user_setting(KEY, serde_json::json!(learned))?;
        self.learned = learned;
        self.subsystem
            .reload_mappings()
            .map_err(|e| e.to_string())?;
        self.load_mappings();
        Ok(())
    }

    pub fn forget(&mut self, id: u32) -> Result<(), String> {
        self.store(id.into(), None)?;
        self.message = "Mapping removed.".into();
        Ok(())
    }

    pub fn skip(&mut self) {
        if let Some(learner) = &mut self.learner {
            learner.index += 1;
            learner.released = false;
        }
    }

    pub fn learning(&mut self) -> (String, String) {
        if let Some(learner) = &mut self.learner {
            if !learner.joystick.connected() {
                self.message = "The controller disconnected.".into();
                self.learner = None;
            } else {
                learner.sample();
                if let Some((_, prompt)) = STEPS.get(learner.index) {
                    return (
                        (*prompt).into(),
                        format!("{} of {}", learner.index + 1, STEPS.len()),
                    );
                }
                if let Some(done) = self.learner.take() {
                    self.message = match self.store(done.joystick.id(), Some(done.bindings)) {
                        Ok(()) => "Mapping saved.".into(),
                        Err(error) => error,
                    };
                }
            }
        }
        (String::new(), self.message.clone())
    }
}
