//! The in-game stats overlay (docs/rune-gui-rust.md, slice 5): pictures shown per second, guest
//! fields per second, speed and the other figures of spec 06 section 4, in a corner of the game
//! window. The session's figures come from `HostLink::stats` (refreshed twice a second); the
//! pictures-per-second count is the frame sink's. Its preferences live in the per-user settings
//! file under `overlay`, edited on the settings menu's Overlay page; a shortcut shows and hides
//! it while playing.

use crate::host::SessionStats;
use crate::tokens as ui;
use rune::time::Instant;
use rune::{Color as C, El, el};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The per-user settings file's key.
pub const SETTING: &str = "overlay";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Corner {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [
        Corner::TopLeft,
        Corner::TopRight,
        Corner::BottomLeft,
        Corner::BottomRight,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Corner::TopLeft => "Top left",
            Corner::TopRight => "Top right",
            Corner::BottomLeft => "Bottom left",
            Corner::BottomRight => "Bottom right",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Size {
    Small,
    #[default]
    Medium,
    Large,
}

impl Size {
    pub const ALL: [Size; 3] = [Size::Small, Size::Medium, Size::Large];

    pub fn label(self) -> &'static str {
        match self {
            Size::Small => "Small",
            Size::Medium => "Medium",
            Size::Large => "Large",
        }
    }

    /// Text size in points.
    fn points(self) -> f32 {
        match self {
            Size::Small => ui::STATS[0],
            Size::Medium => ui::STATS[1],
            Size::Large => ui::STATS[2],
        }
    }
}

/// One figure the overlay can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stat {
    /// Pictures the window received per second.
    Fps,
    /// Guest fields per second.
    Fields,
    /// Guest time per host time.
    Speed,
    /// Host milliseconds per guest field.
    FrameTime,
    /// Queued audio.
    Audio,
    /// The fallback executor's share of guest instructions.
    Fallback,
}

impl Stat {
    pub const ALL: [Stat; 6] = [
        Stat::Fps,
        Stat::Fields,
        Stat::Speed,
        Stat::FrameTime,
        Stat::Audio,
        Stat::Fallback,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Stat::Fps => "Pictures per second",
            Stat::Fields => "Fields per second",
            Stat::Speed => "Speed",
            Stat::FrameTime => "Frame time",
            Stat::Audio => "Audio queue",
            Stat::Fallback => "Fallback share",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Stat::Fps => "fps",
            Stat::Fields => "fields",
            Stat::Speed => "speed",
            Stat::FrameTime => "frame_time",
            Stat::Audio => "audio",
            Stat::Fallback => "fallback",
        }
    }
}

/// Keys the shortcut may use: function keys the session doesn't claim (F1 returns to the menu,
/// F5 calibrates the pointer), so the shortcut never takes a key a game is bound to.
pub const SHORTCUTS: [&str; 10] = [
    "f2", "f3", "f4", "f6", "f7", "f8", "f9", "f10", "f11", "f12",
];

/// The overlay's preferences.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overlay {
    pub shown: bool,
    pub corner: Corner,
    /// Shown figures, in [`Stat::ALL`] order.
    pub stats: Vec<Stat>,
    pub size: Size,
    /// Background opacity in percent, 0–100.
    pub opacity: u8,
    /// A key name from [`SHORTCUTS`].
    pub shortcut: String,
}

impl Default for Overlay {
    fn default() -> Self {
        Overlay {
            shown: false,
            corner: Corner::TopLeft,
            stats: vec![Stat::Fps, Stat::Fields, Stat::Speed],
            size: Size::Medium,
            opacity: 60,
            shortcut: "f3".into(),
        }
    }
}

impl Overlay {
    /// Reads the settings file's entry; anything unreadable falls back to the defaults.
    pub fn from_value(value: Option<&serde_json::Value>) -> Self {
        let mut overlay: Overlay = value
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default();
        overlay.normalise();
        overlay
    }

    pub fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("overlay preferences serialise")
    }

    fn normalise(&mut self) {
        self.stats.sort();
        self.stats.dedup();
        self.opacity = self.opacity.min(100);
        if !SHORTCUTS.contains(&self.shortcut.as_str()) {
            self.shortcut = Overlay::default().shortcut;
        }
    }

    pub fn toggle_stat(&mut self, stat: Stat) {
        if let Some(at) = self.stats.iter().position(|&s| s == stat) {
            self.stats.remove(at);
        } else {
            self.stats.push(stat);
            self.stats.sort();
        }
    }

    /// Moves the shortcut to the next (or previous) key on offer.
    pub fn cycle_shortcut(&mut self, forward: bool) {
        let n = SHORTCUTS.len();
        let at = SHORTCUTS
            .iter()
            .position(|&k| k == self.shortcut)
            .unwrap_or(0);
        let next = if forward {
            (at + 1) % n
        } else {
            (at + n - 1) % n
        };
        self.shortcut = SHORTCUTS[next].into();
    }

    pub fn step_opacity(&mut self, up: bool) {
        self.opacity = if up {
            (self.opacity + 10).min(100)
        } else {
            self.opacity.saturating_sub(10)
        };
    }
}

/// Counts pictures and keeps the latest figures for the overlay.
#[derive(Debug)]
pub struct Meter {
    since: Instant,
    pushed: u64,
    pub fps: Option<f64>,
    pub session: Option<SessionStats>,
}

impl Meter {
    pub fn new(pushed: u64) -> Self {
        Meter {
            since: Instant::now(),
            pushed,
            fps: None,
            session: None,
        }
    }

    /// Takes the sink's picture count and the session's figures; true when what shows changed.
    pub fn sample(&mut self, now: Instant, pushed: u64, session: Option<SessionStats>) -> bool {
        let mut changed = session != self.session;
        self.session = session;
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed >= Duration::from_millis(500) {
            self.fps = Some(pushed.saturating_sub(self.pushed) as f64 / elapsed.as_secs_f64());
            self.pushed = pushed;
            self.since = now;
            changed = true;
        }
        changed
    }

    /// The overlay's lines for `stats`; a figure not known yet shows a dash.
    pub fn lines(&self, stats: &[Stat]) -> Vec<String> {
        let session = self.session;
        let figure = |f: &dyn Fn(&SessionStats) -> String| session.as_ref().map_or("–".into(), f);
        stats
            .iter()
            .map(|stat| match stat {
                Stat::Fps => format!(
                    "FPS {}",
                    self.fps.map_or("–".into(), |fps| format!("{fps:.1}"))
                ),
                Stat::Fields => {
                    format!("VPS {}", figure(&|s| format!("{:.1}", s.fields_per_second)))
                }
                Stat::Speed => format!("Speed {}", figure(&|s| format!("{:.0} %", s.speed * 100.))),
                Stat::FrameTime => {
                    format!("Frame {}", figure(&|s| format!("{:.2} ms", s.field_ms)))
                }
                Stat::Audio => format!("Audio {}", figure(&|s| format!("{:.0} ms", s.audio_ms))),
                Stat::Fallback => {
                    format!(
                        "Fallback {}",
                        figure(&|s| format!("{:.1} %", s.fallback * 100.))
                    )
                }
            })
            .collect()
    }
}

/// The overlay as edited on its settings page, with a game's usual figures, in its corner of
/// `[x, y, w, h]`. One that is switched off shows faintly.
pub fn preview(overlay: &Overlay, [x, y, w, h]: [f32; 4]) -> Option<El> {
    let mut meter = Meter::new(0);
    meter.fps = Some(60.);
    meter.session = Some(SessionStats {
        speed: 1.,
        fields_per_second: 59.9,
        field_ms: 6.2,
        audio_ms: 48.,
        fallback: 0.,
    });
    let shown = Overlay {
        shown: true,
        ..overlay.clone()
    };
    Some(
        el().key("overlay-preview")
            .absolute(x, y)
            .size(w, h)
            .opacity(if overlay.shown { 1. } else { 0.4 })
            .child(view(&shown, &meter, w, h, [0.; 2])?),
    )
}

/// The overlay's width and height in points.
pub fn size(overlay: &Overlay) -> [f32; 2] {
    let n = overlay.size.points();
    [n * 9.5, n * 1.4 * overlay.stats.len() as f32 + n * 1.3]
}

/// The overlay over a `w`×`h` window, or nothing when it is hidden or shows no figures.
/// `buttons` are the heights of what the window has at its top left and top right.
pub fn view(overlay: &Overlay, meter: &Meter, w: f32, h: f32, buttons: [f32; 2]) -> Option<El> {
    if !overlay.shown || overlay.stats.is_empty() {
        return None;
    }
    let lines = meter.lines(&overlay.stats);
    let n = overlay.size.points();
    let pad = n * 0.65;
    let line_h = n * 1.4;
    let [box_w, box_h] = size(overlay);
    let margin = ui::GAP;
    let x = match overlay.corner {
        Corner::TopLeft | Corner::BottomLeft => margin,
        Corner::TopRight | Corner::BottomRight => (w - box_w - margin).max(0.),
    };
    let y = match overlay.corner {
        Corner::TopLeft => margin.max(buttons[0]),
        Corner::TopRight => margin.max(buttons[1]),
        Corner::BottomLeft | Corner::BottomRight => (h - box_h - margin).max(0.),
    };
    let alpha = f32::from(overlay.opacity) / 100.;
    let mut panel = el()
        .key("overlay")
        .size(box_w, box_h)
        .absolute(x, y)
        .radius(pad)
        // The HOME bars' slate, with a thin cyan edge.
        .fill(C::srgb(ui::palette().bar_base).alpha(alpha))
        .border(ui::RULE / 2., C::srgb(ui::palette().glow).alpha(alpha));
    for (i, line) in lines.into_iter().enumerate() {
        panel = panel.child(
            ui::label(line, n)
                .color(C::WHITE)
                .absolute(pad, pad + i as f32 * line_h),
        );
    }
    Some(panel)
}

/// The mark while play is recorded: a red dot and the time so far, across from the stats.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn recording(seconds: u64, overlay: &Overlay, w: f32, buttons: [f32; 2]) -> El {
    let n = Size::Medium.points();
    let pad = n * 0.6;
    let text = format!("REC {}:{:02}", seconds / 60, seconds % 60);
    let (box_w, box_h) = (n * (text.len() as f32 * 0.62 + 2.6), n * 2.2);
    let right = !(overlay.shown && overlay.corner == Corner::TopRight);
    let (x, y) = if right {
        ((w - box_w - ui::GAP).max(0.), ui::GAP.max(buttons[1]))
    } else {
        (ui::GAP, ui::GAP.max(buttons[0]))
    };
    el().key("recording")
        .size(box_w, box_h)
        .absolute(x, y)
        .radius(box_h / 2.)
        .fill(C::srgb(ui::palette().bar_base).alpha(0.8))
        .child(
            el().absolute(pad, (box_h - n * 0.8) / 2.)
                .size(n * 0.8, n * 0.8)
                .radius(n * 0.4)
                .fill(C::srgb(0xe5_3e_3e)),
        )
        .child(
            ui::label(text, n)
                .color(C::WHITE)
                .absolute(pad + n * 1.2, (box_h - n * 1.25) / 2.),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preferences_read_back_and_bad_entries_fall_back() {
        let mut overlay = Overlay {
            shown: true,
            corner: Corner::BottomRight,
            ..Overlay::default()
        };
        overlay.toggle_stat(Stat::Audio);
        overlay.toggle_stat(Stat::Fps);
        assert_eq!(overlay.stats, [Stat::Fields, Stat::Speed, Stat::Audio]);
        assert_eq!(Overlay::from_value(Some(&overlay.to_value())), overlay);
        let odd = json!({"shown": true, "shortcut": "escape", "opacity": 250, "stats": ["speed", "fps", "speed"]});
        let read = Overlay::from_value(Some(&odd));
        assert_eq!(read.shortcut, "f3");
        assert_eq!(read.opacity, 100);
        assert_eq!(read.stats, [Stat::Fps, Stat::Speed]);
        assert_eq!(
            Overlay::from_value(Some(&json!("nonsense"))),
            Overlay::default()
        );
    }

    #[test]
    fn the_meter_counts_pictures_per_half_second_and_shows_dashes_until_known() {
        let start = Instant::now();
        let mut meter = Meter {
            since: start,
            pushed: 10,
            fps: None,
            session: None,
        };
        assert_eq!(meter.lines(&[Stat::Fps, Stat::Speed]), ["FPS –", "Speed –"]);
        assert!(!meter.sample(start + Duration::from_millis(100), 16, None));
        let stats = SessionStats {
            speed: 0.995,
            fields_per_second: 59.7,
            ..SessionStats::default()
        };
        assert!(meter.sample(start + Duration::from_millis(500), 40, Some(stats)));
        assert_eq!(
            meter.lines(&[Stat::Fps, Stat::Fields, Stat::Speed]),
            ["FPS 60.0", "VPS 59.7", "Speed 100 %"]
        );
    }
}
