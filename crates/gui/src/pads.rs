//! Controller navigation for the menus, shared by the desktop shell and the browser's Rune
//! shell: D-pad and left stick move with key-like repeat, A selects, B goes back, and the
//! menu button (Start, Options or −) opens a tile's menu, and the shoulder buttons turn the page.
//!
//! A sample is one controller's inputs in the bindings' order (`a`, `b`, `x`, `y`, `menu`,
//! `left`, `right`, `down`, `up`, …, `left_x` at 12, `left_y` at 13, `home` at 18; README),
//! buttons 0 to 1 and axes -1 to 1 with up and right positive.

use std::time::Duration;

/// One step of menu navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Navigate {
    Left,
    Right,
    Up,
    Down,
    Select,
    Back,
    /// The menu button: a tile's Start/Remove/Rebuild menu.
    Menu,
    /// The shoulder buttons: the previous and next page.
    PageLeft,
    PageRight,
}

/// The `home` input's place in a sample (a gamepad's Guide button).
pub const HOME: usize = 18;

/// Turns controller presses into navigation with key-like repeat: the first press at once,
/// held moves again after 400 ms and then every 120 ms; select and back only once per press.
#[derive(Default)]
pub struct PadNavigation {
    held: Option<(Navigate, Duration)>,
    repeated: bool,
}

impl PadNavigation {
    /// The navigation for this sample of every connected controller; `now` is any monotonic
    /// clock.
    pub fn step<'a>(
        &mut self,
        samples: impl IntoIterator<Item = &'a [f32]>,
        now: Duration,
    ) -> Vec<Navigate> {
        let value = |v: &[f32], i: usize| v.get(i).copied().unwrap_or(0.0);
        let mut current = None;
        for v in samples {
            let pressed = [
                (value(v, 5) > 0.5 || value(v, 12) < -0.6, Navigate::Left),
                (value(v, 6) > 0.5 || value(v, 12) > 0.6, Navigate::Right),
                (value(v, 8) > 0.5 || value(v, 13) > 0.6, Navigate::Up),
                (value(v, 7) > 0.5 || value(v, 13) < -0.6, Navigate::Down),
                (value(v, 0) > 0.5, Navigate::Select),
                (value(v, 1) > 0.5, Navigate::Back),
                (value(v, 4) > 0.5, Navigate::Menu),
                (value(v, 16) > 0.5, Navigate::PageLeft),
                (value(v, 9) > 0.5, Navigate::PageRight),
            ];
            if let Some((_, input)) = pressed.into_iter().find(|(held, _)| *held) {
                current = Some(input);
                break;
            }
        }
        match (current, self.held) {
            (None, _) => {
                self.held = None;
                Vec::new()
            }
            (Some(input), Some((held, since))) if held == input => {
                let delay = if self.repeated { 120 } else { 400 };
                if !matches!(input, Navigate::Select | Navigate::Back | Navigate::Menu)
                    && now.saturating_sub(since) >= Duration::from_millis(delay)
                {
                    self.held = Some((input, now));
                    self.repeated = true;
                    vec![input]
                } else {
                    Vec::new()
                }
            }
            (Some(input), _) => {
                self.held = Some((input, now));
                self.repeated = false;
                vec![input]
            }
        }
    }
}

/// Edge detection for one button across all controllers (HOME on a gamepad's Guide).
#[derive(Default)]
pub struct PadButton {
    held: bool,
}

impl PadButton {
    /// Ignores a press already held now (the one that opened a screen) until it is released.
    pub fn ignore_held(&mut self) {
        self.held = true;
    }

    /// True once when any controller presses input `index`.
    pub fn pressed<'a>(
        &mut self,
        samples: impl IntoIterator<Item = &'a [f32]>,
        index: usize,
    ) -> bool {
        let down = samples
            .into_iter()
            .any(|v| v.get(index).is_some_and(|value| *value > 0.5));
        let pressed = down && !self.held;
        self.held = down;
        pressed
    }
}
