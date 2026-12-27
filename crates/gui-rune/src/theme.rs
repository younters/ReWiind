//! How the Rune views look: light or dark, and the accent colour. One choice for the views on
//! the UI thread. The game may start in another process or browser tab, so it reads the same
//! saved choice when it first draws the shell.

use std::cell::Cell;

/// Light or dark, or whichever the system (or the browser) shows now.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Appearance {
    #[default]
    Auto,
    Light,
    Dark,
}

/// The colour of rims, glows and highlights. Each works on the light and the dark surfaces.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Accent {
    #[default]
    Blue,
    Red,
    Green,
    Orange,
    Pink,
    Purple,
    Silver,
}

type Key = &'static str;
const APPEARANCE: Key = if cfg!(target_arch = "wasm32") {
    "alchemii-rune-appearance"
} else {
    "rune_appearance"
};
const ACCENT: Key = if cfg!(target_arch = "wasm32") {
    "alchemii-rune-color"
} else {
    "rune_color"
};
/// The one choice from before appearance and colour were separate. Games built then still read
/// it, so every change also writes the nearest name they know.
const THEME: Key = if cfg!(target_arch = "wasm32") {
    "alchemii-rune-theme"
} else {
    "rune_theme"
};
const REDUCE: Key = if cfg!(target_arch = "wasm32") {
    "alchemii-rune-reduce-motion"
} else {
    "rune_reduce_motion"
};

pub fn reduced() -> bool {
    REDUCED.get()
}
pub fn save_reduced(on: bool) -> Result<(), String> {
    storage::save(REDUCE, if on { "on" } else { "off" })?;
    REDUCED.set(on);
    Ok(())
}
fn read_reduced() -> bool {
    storage::read(REDUCE).as_deref() == Some("on")
}
thread_local! {
    static REDUCED: Cell<bool> = Cell::new(read_reduced());
    static CHOSEN: Cell<(Appearance, Accent)> = Cell::new(load());
    static SYSTEM_DARK: Cell<bool> = const { Cell::new(false) };
    static SYSTEM_REDUCED: Cell<bool> = const { Cell::new(false) };
}

impl Appearance {
    pub(crate) const ALL: [Self; 3] = [Self::Auto, Self::Light, Self::Dark];

    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

impl Accent {
    pub(crate) const ALL: [Self; 7] = [
        Self::Blue,
        Self::Red,
        Self::Green,
        Self::Orange,
        Self::Pink,
        Self::Purple,
        Self::Silver,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Blue => "Blue",
            Self::Red => "Red",
            Self::Green => "Green",
            Self::Orange => "Orange",
            Self::Pink => "Pink",
            Self::Purple => "Purple",
            Self::Silver => "Silver",
        }
    }
}

pub fn appearance() -> Appearance {
    CHOSEN.get().0
}

pub fn accent() -> Accent {
    CHOSEN.get().1
}

/// The dark surfaces show now.
pub fn dark() -> bool {
    match appearance() {
        Appearance::Auto => SYSTEM_DARK.get(),
        chosen => chosen == Appearance::Dark,
    }
}

/// Each view says what the system shows, so Auto changes with it.
pub fn follow(system_dark: bool) {
    SYSTEM_DARK.set(system_dark);
}

/// Each view says whether the system asks for less motion.
pub fn follow_motion(system_reduced: bool) {
    SYSTEM_REDUCED.set(system_reduced);
}

/// Pictures that would move by themselves stay still.
pub fn still() -> bool {
    REDUCED.get() || SYSTEM_REDUCED.get()
}

/// Shows and saves the choice.
pub fn choose(appearance: Appearance, accent: Accent) -> Result<(), String> {
    CHOSEN.set((appearance, accent));
    storage::save(APPEARANCE, appearance.name())?;
    storage::save(ACCENT, accent.name())?;
    storage::save(THEME, before(dark(), accent))
}

pub fn reload() {
    crate::sound::reload();
    CHOSEN.set(load());
    REDUCED.set(read_reduced());
}

fn load() -> (Appearance, Accent) {
    read(
        storage::read(APPEARANCE).as_deref(),
        storage::read(ACCENT).as_deref(),
        storage::read(THEME).as_deref(),
    )
}

/// The saved choice. Without one, the old single theme keeps its look; without that, Auto.
fn read(appearance: Option<&str>, accent: Option<&str>, old: Option<&str>) -> (Appearance, Accent) {
    let (old_appearance, old_accent) = match old {
        Some("Light") => (Appearance::Light, Accent::Blue),
        Some("Dark") => (Appearance::Dark, Accent::Blue),
        Some("Blood red") => (Appearance::Dark, Accent::Red),
        Some("Green") => (Appearance::Dark, Accent::Green),
        _ => Default::default(),
    };
    let named = |name: &str| Appearance::ALL.into_iter().find(|v| v.name() == name);
    let colored = |name: &str| Accent::ALL.into_iter().find(|v| v.name() == name);
    (
        appearance.and_then(named).unwrap_or(old_appearance),
        accent.and_then(colored).unwrap_or(old_accent),
    )
}

/// The nearest theme of games built before the split.
fn before(dark: bool, accent: Accent) -> &'static str {
    match (dark, accent) {
        (false, _) => "Light",
        (true, Accent::Red) => "Blood red",
        (true, Accent::Green) => "Green",
        (true, _) => "Dark",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_theme_keeps_its_look_and_old_games_get_a_name_they_know() {
        assert_eq!(read(None, None, None), (Appearance::Auto, Accent::Blue));
        assert_eq!(
            read(None, None, Some("Light")),
            (Appearance::Light, Accent::Blue)
        );
        assert_eq!(
            read(None, None, Some("Blood red")),
            (Appearance::Dark, Accent::Red)
        );
        assert_eq!(
            read(Some("Auto"), Some("Pink"), Some("Green")),
            (Appearance::Auto, Accent::Pink)
        );
        for dark in [false, true] {
            for accent in Accent::ALL {
                assert!(["Light", "Dark", "Blood red", "Green"].contains(&before(dark, accent)));
            }
        }
    }

    #[test]
    fn auto_follows_the_system_and_a_choice_does_not() {
        follow(true);
        assert!(dark());
        follow(false);
        assert!(!dark());
        choose(Appearance::Dark, Accent::Blue).unwrap();
        assert!(dark());
        choose(Appearance::Auto, Accent::Blue).unwrap();
    }
}

#[cfg(all(not(test), not(target_arch = "wasm32")))]
pub(crate) mod storage {
    use alchemii_runtime::desktop::{save_user_setting, user_setting};

    pub fn read(key: super::Key) -> Option<String> {
        Some(user_setting(key).ok()??.as_str()?.to_owned())
    }

    pub fn save(key: super::Key, name: &str) -> Result<(), String> {
        save_user_setting(key, name.into())
    }

    pub fn read_value(key: super::Key) -> Option<serde_json::Value> {
        user_setting(key).ok()?
    }

    pub fn save_value(key: super::Key, value: serde_json::Value) -> Result<(), String> {
        save_user_setting(key, value)
    }
}

#[cfg(all(not(test), target_arch = "wasm32"))]
pub(crate) mod storage {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(catch, js_namespace = localStorage, js_name = getItem)]
        fn get(key: &str) -> Result<Option<String>, JsValue>;
        #[wasm_bindgen(catch, js_namespace = localStorage, js_name = setItem)]
        fn set(key: &str, value: &str) -> Result<(), JsValue>;
    }

    pub fn read(key: super::Key) -> Option<String> {
        get(key).ok().flatten()
    }

    pub fn save(key: super::Key, name: &str) -> Result<(), String> {
        set(key, name).map_err(|_| "Browser storage unavailable.".into())
    }

    pub fn read_value(key: super::Key) -> Option<serde_json::Value> {
        serde_json::from_str(&read(key)?).ok()
    }

    pub fn save_value(key: super::Key, value: serde_json::Value) -> Result<(), String> {
        save(key, &value.to_string())
    }
}

// Headless captures and tests must never read or write a user's settings.
#[cfg(test)]
pub(crate) mod storage {
    pub fn read(_: super::Key) -> Option<String> {
        None
    }
    pub fn save(_: super::Key, _: &str) -> Result<(), String> {
        Ok(())
    }
    thread_local! {
        static VALUES: std::cell::RefCell<std::collections::HashMap<super::Key, serde_json::Value>> =
            std::cell::RefCell::default();
    }
    pub fn read_value(key: super::Key) -> Option<serde_json::Value> {
        VALUES.with_borrow(|values| values.get(key).cloned())
    }
    pub fn save_value(key: super::Key, value: serde_json::Value) -> Result<(), String> {
        VALUES.with_borrow_mut(|values| values.insert(key, value));
        Ok(())
    }
}
