//! A line from the session over the running game, for a few seconds. While HOME is open it has
//! its own place for these lines ([`crate::frame::status`]).

use crate::frame::{Frame, lines};
use crate::overlay::{Corner, Overlay};
use crate::tokens::{self as ui, label, motion};
use rune::time::Instant;
use rune::{Color as C, El, Tx, col, el};
use std::time::Duration;

/// The smallest text, in points: a game's window can be small.
const SMALLEST: f32 = 14.;

#[derive(Default)]
pub(crate) struct Notice {
    text: String,
    /// When it goes. None until the player can see it.
    until: Option<Instant>,
}

impl Notice {
    /// What the home menu has to say over the title it starts.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_env() -> Self {
        let mut notice = Notice::default();
        if let Ok(text) = std::env::var(crate::main_screen::NOTICE_ENV) {
            notice.say(text);
        }
        notice
    }

    pub fn say(&mut self, text: String) {
        *self = Notice { text, until: None };
    }

    pub fn take(&mut self) -> String {
        std::mem::take(self).text
    }

    /// Long enough to look down and read it.
    fn time(&self) -> Duration {
        Duration::from_millis(2_500 + 60 * self.text.chars().count().min(120) as u64)
    }

    /// Counts the time while the game is `seen`. Whether the line went.
    pub fn tick(&mut self, seen: bool, tx: &mut Tx) -> bool {
        if self.text.is_empty() || !seen {
            return false;
        }
        let time = self.time();
        let left = self
            .until
            .get_or_insert_with(|| Instant::now() + time)
            .saturating_duration_since(Instant::now());
        if left.is_zero() {
            *self = Notice::default();
            return true;
        }
        tx.wake_after(left);
        false
    }

    /// At the lower edge of the window, where one or two lines stay clear of what a picture says
    /// at its bottom (the Wii Menu's "Press A", which ends at 87%), or at the top where the figures are at the bottom.
    pub fn view(&self, overlay: &Overlay, w: f32, h: f32, title_bar: f32) -> El {
        let layer =
            motion::respect_preference(el().key("notice-layer").size(w, h).absolute(0., 0.));
        if self.text.is_empty() {
            return layer;
        }
        let size = (ui::NOTE * Frame::new(w, h, None).u).max(SMALLEST);
        let (side, step) = (size * 1.4, size * 1.35);
        let room = (w - 2. * side - 32.).min(size * 40.);
        let lines = lines(&self.text, size, room);
        let height = step * lines.len() as f32 + size * 1.1;
        let low =
            overlay.shown && matches!(overlay.corner, Corner::BottomLeft | Corner::BottomRight);
        let y = if low {
            title_bar + 16.
        } else {
            h - height - (h * 0.015).max(6.)
        };
        let mut text = col().items_center();
        for line in lines {
            text = text.child(
                el().h(step)
                    .center()
                    .child(label(line, size).color(C::WHITE)),
            );
        }
        layer.child(motion::page(
            el().key("notice")
                .absolute(0., y)
                .size(w, height)
                .center()
                .child(
                    el().key("notice-box")
                        .h(height)
                        .px(side)
                        .radius((height / 2.).min(size * 1.25))
                        .fill(C::srgb(0x0c0d0f).alpha(0.86))
                        .center()
                        .child(text),
                ),
            size / ui::NOTE,
        ))
    }
}
