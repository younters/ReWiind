//! The small menu in the window's title bar, with two choices that have nothing to do with each
//! other: which home screen the app has, Alchemii's own or the player's own Wii Menu, and which
//! HOME Menu a Wii game opens, Alchemii's or the one on its disc (specs 06d and 07). The home
//! menu shows it over its tiles, and a title's window while it is a window, or in full screen
//! with its HOME screen.

use crate::cue::{self, Cue};
use crate::focus::{self, Focused, target};
use crate::glyph::{self, Glyph};
use crate::host::Navigate;
use crate::theme;
use crate::tokens::{self as ui, label};
use rune::{Color as C, El, Tx, col, el, row};
use serde::{Deserialize, Serialize};

/// Tells a title's window about the main screen ([`Place`]). Without it that choice isn't offered.
pub const PLACE_ENV: &str = "ALCHEMII_MAIN_SCREEN";

/// Tells the Wii Menu's window what can be in its drive ([`crate::panels::Discs`]).
pub const DISCS_ENV: &str = "ALCHEMII_DISCS";

/// Tells the Wii Menu's window what went wrong before it came back, as its first line.
pub const NOTICE_ENV: &str = "ALCHEMII_NOTICE";

/// What a title's window has to do with the main screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// It is the Wii Menu, as the main screen.
    WiiMenu,
    /// A game, which goes back to this one when it ends.
    Game(MainScreen),
}

impl Place {
    pub fn name(self) -> &'static str {
        match self {
            Place::WiiMenu => "here",
            Place::Game(main) => main.key(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn from_env() -> Option<Self> {
        let name = std::env::var(PLACE_ENV).ok()?;
        [Place::WiiMenu]
            .into_iter()
            .chain(MainScreen::ALL.map(Place::Game))
            .find(|place| place.name() == name)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MainScreen {
    #[default]
    Alchemii,
    WiiMenu,
}

impl MainScreen {
    pub const ALL: [MainScreen; 2] = [MainScreen::Alchemii, MainScreen::WiiMenu];

    pub fn name(self) -> &'static str {
        match self {
            MainScreen::Alchemii => "Alchemii",
            MainScreen::WiiMenu => "Wii",
        }
    }

    /// The element key of its line in the menu.
    pub(crate) fn key(self) -> &'static str {
        match self {
            MainScreen::Alchemii => "title-home-alchemii",
            MainScreen::WiiMenu => "title-home-wii",
        }
    }
}

/// How far the player's own Wii Menu is.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum WiiMenu {
    /// The player has not said where it is.
    #[default]
    Unknown,
    /// Looking where the player said.
    Looking,
    /// There is none.
    Missing,
    /// The newest one there, in the disc of this name, and what else to know before adding it.
    Found { disc: String, note: String },
    /// Being installed and built: the stage, and how far it is when that is known.
    Installing {
        stage: String,
        progress: Option<f32>,
    },
    /// It is installed and only needs its build.
    Installed,
    /// It did not work, and why. `installed`: only its build is missing.
    Failed { reason: String, installed: bool },
    /// Installed: the tile key that starts it.
    Ready { key: String },
}

/// The title bar's height in points. macOS draws the window's own buttons at its left; the
/// other systems have a title bar of their own above the window, and this is a strip under it.
pub(crate) const BAR: f32 = 32.;
const HEIGHT: f32 = 24.;
/// The right end of the macOS window buttons.
const BUTTONS: f32 = 84.;
const SIZE: f32 = 12.5;

/// The home screen's part of the menu.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Home {
    /// There is no Wii Menu yet.
    Add,
    /// It is being added: how far that is.
    Adding(String),
    At(MainScreen),
}

/// What the menu offers here. A part that has no meaning here is left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Choices {
    pub home: Option<Home>,
    /// Wii games open their own HOME Menu.
    pub guest: Option<bool>,
}

impl Choices {
    pub(crate) fn any(&self) -> bool {
        self.home.is_some() || self.guest.is_some()
    }

    /// What the title bar says.
    fn title(&self) -> &str {
        match &self.home {
            Some(Home::Adding(far)) => far,
            Some(Home::At(main)) => main.name(),
            Some(Home::Add) => MainScreen::Alchemii.name(),
            None => "HOME Menu",
        }
    }

    fn lines(&self) -> Vec<Line<'_>> {
        let mut lines = Vec::new();
        let pick = |key, text, chosen, does| Line::Pick {
            key,
            text,
            chosen,
            does,
        };
        if let Some(home) = &self.home {
            lines.push(Line::Head("Home screen"));
            let at = |main| match home {
                Home::At(at) => *at == main,
                _ => main == MainScreen::Alchemii,
            };
            let own = MainScreen::Alchemii;
            lines.push(pick(own.key(), own.name(), at(own), Choice::Home(own)));
            lines.push(match home {
                Home::At(_) => {
                    let wii = MainScreen::WiiMenu;
                    pick(wii.key(), wii.name(), at(wii), Choice::Home(wii))
                }
                Home::Add => pick("title-home-add", "Add the Wii Menu…", false, Choice::Add),
                Home::Adding(far) => pick("title-home-add", far, false, Choice::Add),
            });
        }
        if let Some(guest) = self.guest {
            if !lines.is_empty() {
                lines.push(Line::Rule);
            }
            lines.push(Line::Head("HOME Menu in games"));
            for (key, name, own) in [
                ("title-guest-alchemii", "Alchemii", false),
                ("title-guest-wii", "Wii", true),
            ] {
                lines.push(pick(key, name, guest == own, Choice::Guest(own)));
            }
            lines.push(Line::Note("Hold HOME or press Escape for Alchemii’s."));
        }
        lines
    }
}

enum Line<'a> {
    Head(&'a str),
    Pick {
        key: &'static str,
        text: &'a str,
        chosen: bool,
        does: Choice,
    },
    Note(&'a str),
    Rule,
}

impl Line<'_> {
    fn height(&self) -> f32 {
        match self {
            Line::Head(_) => 26.,
            Line::Pick { .. } => 30.,
            Line::Note(_) => 24.,
            Line::Rule => 13.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Choice {
    Open,
    Close,
    Home(MainScreen),
    Add,
    Guest(bool),
}

/// A window with this menu in its title bar.
pub(crate) trait Titled: Focused {
    fn choices(&self) -> Choices;
    fn title_open(&self) -> bool;
    fn choose(&mut self, choice: Choice, tx: &mut Tx);
}

/// Presses the control of this menu with the element key `key`, as a click on it does: the
/// button, or a line while the menu is open. False when it isn't there.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn press<S: Titled>(s: &mut S, key: &str, tx: &mut Tx) -> bool {
    let choices = s.choices();
    let choice = if !choices.any() {
        None
    } else if key == "title-menu" {
        Some(if s.title_open() {
            Choice::Close
        } else {
            Choice::Open
        })
    } else {
        choices.lines().iter().find_map(|line| match line {
            Line::Pick { key: own, does, .. } if s.title_open() && *own == key => Some(*does),
            _ => None,
        })
    };
    let Some(choice) = choice else { return false };
    s.choose(choice, tx);
    true
}

/// Presses for unattended checks, `<seconds>=<element key>[,…]` in the variable `name`, the
/// next one last.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn presses(name: &str) -> Vec<(std::time::Instant, String)> {
    let now = std::time::Instant::now();
    std::env::var(name)
        .unwrap_or_default()
        .split(',')
        .filter_map(|press| press.trim().split_once('='))
        .filter_map(|(seconds, key)| {
            let after = std::time::Duration::try_from_secs_f64(seconds.parse().ok()?).ok()?;
            Some((now.checked_add(after)?, key.to_owned()))
        })
        .rev()
        .collect()
}

/// Where the button stands in a window `w` points wide: at the right, where a picture with the
/// shape of a television leaves the window empty.
///
/// Over HOME, whose Close button is there, `aside` says where the button ends and the height of
/// its middle.
fn place(w: f32, text: &str, aside: Option<[f32; 2]>) -> [f32; 4] {
    if let Some([end, middle]) = aside {
        let width = wide(text);
        return [end - width, middle - HEIGHT / 2., width, HEIGHT];
    }
    let least = if cfg!(target_os = "macos") {
        BUTTONS
    } else {
        ui::GAP
    };
    let width = wide(text).min(w - ui::GAP - least);
    [w - ui::GAP - width, (BAR - HEIGHT) / 2., width, HEIGHT]
}

fn wide(text: &str) -> f32 {
    text.chars().count() as f32 * SIZE * 0.6 + 58.
}

/// How wide the button is, or 0 without one.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn width<S: Titled>(s: &S) -> f32 {
    let choices = s.choices();
    if choices.any() {
        wide(choices.title())
    } else {
        0.
    }
}

/// The part of the window that moves it. The window leaves dragging to the scene, so that a
/// press on the menu's button never moves it. Controls drawn after this keep their presses.
pub(crate) fn drag_band(w: f32) -> El {
    el().key("title-bar")
        .absolute(0., 0.)
        .size(w, BAR)
        .window_drag()
}

/// The menu's button and, when it is open, the menu. It comes after the page's own controls, so
/// the focus starts on those; an open menu has the focus to itself.
pub(crate) fn view<S: Titled>(s: &S, w: f32, h: f32, aside: Option<[f32; 2]>) -> Option<El> {
    let choices = s.choices();
    if !choices.any() {
        return None;
    }
    let open = s.title_open();
    let rect = place(w, choices.title(), aside);
    let button = button(s, &choices, rect, open);
    Some(if open {
        el().key("title-menu-layer")
            .absolute(0., 0.)
            .size(w, h)
            .child(
                crate::menu::pressable(
                    el().key("title-away").absolute(0., 0.).size(w, h).hit(),
                    "title-away",
                    "Close",
                    |s: &mut S, tx| s.choose(Choice::Close, tx),
                )
                .cursor(crate::art::NORMAL),
            )
            .child(button)
            .child(sheet(s, &choices, rect, w, h))
    } else {
        button
    })
}

fn button<S: Titled>(s: &S, choices: &Choices, rect: [f32; 4], open: bool) -> El {
    let text = choices.title();
    let [x, y, width, height] = rect;
    let colors = ui::palette();
    let color = C::srgb(colors.text);
    let icon = match &choices.home {
        Some(Home::At(MainScreen::WiiMenu) | Home::Adding(_)) => Glyph::Channels,
        Some(_) => Glyph::Fin,
        None => Glyph::Home,
    };
    let face = ui::raised(el().absolute(0., 0.).size(width, height), colors.face, 0.4)
        .radius(height / 2.)
        .border(1., ui::rim());
    let words = row()
        .absolute(0., 0.)
        .size(width, height)
        .center()
        .gap(6.)
        .child(glyph::view(icon, 13., color, color))
        .child(label(text, SIZE).color(color).max_w(width - 50.).truncate())
        .child(glyph::view(Glyph::Down, 9., color, color));
    target(
        s,
        el().key("title-menu")
            .absolute(x, y)
            .size(width, height)
            .child(face)
            .child(words),
        "title-menu",
        rect,
        "Home screen and HOME Menu",
        move |s: &mut S, tx| s.choose(if open { Choice::Close } else { Choice::Open }, tx),
    )
}

/// How wide the open menu is, and the space inside its edge.
const SHEET: f32 = 290.;
const EDGE: f32 = 8.;

fn sheet<S: Titled>(s: &S, choices: &Choices, under: [f32; 4], w: f32, h: f32) -> El {
    s.focus().begin();
    let lines = choices.lines();
    let height = lines.iter().map(Line::height).sum::<f32>() + 2. * EDGE;
    let width = SHEET.min(w - 2. * ui::GAP);
    let x = (under[0] + under[2] - width).max(ui::GAP);
    let y = (under[1] + under[3] + 6.).min((h - height).max(0.));
    let colors = ui::palette();
    let text = C::srgb(colors.text);
    let mut card = ui::raised(col().absolute(x, y).size(width, height), colors.face, 0.7)
        .key("title-sheet")
        .radius(14.)
        .border(1., ui::rim())
        // A press between the lines doesn't close it.
        .cursor(crate::art::NORMAL)
        .hit();
    let mut top = EDGE;
    for line in &lines {
        let tall = line.height();
        let spot = |e: El| e.absolute(EDGE, top).size(width - 2. * EDGE, tall);
        card = card.child(match line {
            Line::Head(name) => spot(row())
                .items_center()
                .px(10.)
                .child(label(*name, 11.5).color(text.alpha(0.62))),
            Line::Note(note) => spot(row())
                .items_center()
                .px(10.)
                .child(label(*note, 11.).color(text.alpha(0.62)).truncate()),
            Line::Rule => el()
                .absolute(EDGE + 10., top + tall / 2.)
                .size(width - 2. * EDGE - 20., 1.)
                .fill(text.alpha(0.14)),
            Line::Pick {
                key,
                text: name,
                chosen,
                does,
            } => {
                let does = *does;
                let mark = el().size(14., 14.).children(
                    chosen.then(|| glyph::view(Glyph::Check, 14., text, C::srgb(colors.face))),
                );
                let face = spot(row())
                    .items_center()
                    .px(10.)
                    .gap(9.)
                    .child(mark)
                    .child(label(*name, 14.).color(text).max_w(width - 60.).truncate());
                let rect = [x + EDGE, y + top, width - 2. * EDGE, tall];
                let face = if s.focus().focused().as_deref() == Some(*key) {
                    face.radius(9.)
                        .fill(text.alpha(if theme::dark() { 0.1 } else { 0.06 }))
                } else {
                    face
                };
                let name = if *chosen {
                    format!("{name}, chosen")
                } else {
                    (*name).to_owned()
                };
                let line = target(
                    s,
                    face,
                    key.to_string(),
                    rect,
                    &name,
                    move |s: &mut S, tx| {
                        s.choose(does, tx);
                    },
                );
                s.focus().round(9.);
                line
            }
        });
        top += tall;
    }
    card
}

/// A step while the menu is open.
pub(crate) fn navigate<S: Titled>(s: &mut S, step: Navigate, tx: &mut Tx) {
    match step {
        Navigate::Back => {
            cue::play(Cue::Back);
            s.choose(Choice::Close, tx);
        }
        Navigate::PageLeft | Navigate::PageRight | Navigate::Menu => {}
        step => {
            focus::navigate(s, step, tx);
        }
    }
}

/// Puts the focus of a menu that opens on its first line, or of one that closes on its button.
pub(crate) fn focus_on<S: Titled>(s: &S, open: bool) {
    let choices = s.choices();
    let lines = choices.lines();
    let first = lines.iter().find_map(|line| match line {
        Line::Pick { key, chosen, .. } if *chosen => Some(*key),
        _ => None,
    });
    s.focus().put(if open { first } else { Some("title-menu") });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_keeps_clear_of_the_windows_buttons_and_edges() {
        for w in [320., 390., 640., 1280., 2560.] {
            for text in ["Wii", "Alchemii", "Adding the Wii Menu, a long stage 100%"] {
                let [x, y, width, height] = place(w, text, None);
                let left = if cfg!(target_os = "macos") {
                    BUTTONS
                } else {
                    ui::GAP
                };
                assert!(
                    x >= left - 0.01 && x + width <= w - ui::GAP + 0.01,
                    "{w} {text}"
                );
                assert!(y >= 0. && y + height <= BAR);
            }
        }
    }

    #[test]
    fn only_what_works_here_is_offered() {
        let keys = |choices: Choices| -> Vec<&str> {
            choices
                .lines()
                .iter()
                .filter_map(|line| match line {
                    Line::Pick { key, .. } => Some(*key),
                    _ => None,
                })
                .collect()
        };
        assert!(!Choices::default().any());
        let add = Choices {
            home: Some(Home::Add),
            guest: None,
        };
        assert_eq!(keys(add), ["title-home-alchemii", "title-home-add"]);
        let all = Choices {
            home: Some(Home::At(MainScreen::WiiMenu)),
            guest: Some(false),
        };
        let chosen: Vec<_> = all
            .lines()
            .iter()
            .filter_map(|line| match line {
                Line::Pick { key, chosen, .. } if *chosen => Some(*key),
                _ => None,
            })
            .collect();
        assert_eq!(chosen, ["title-home-wii", "title-guest-alchemii"]);
    }
}
