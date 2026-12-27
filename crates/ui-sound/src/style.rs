//! The styles on offer, and which sound uses which. Each style is one file with its own
//! instruments, effects and two pieces, so dropping one is deleting its file and its lines
//! here.

mod air;
mod glass;
mod wood;

use crate::{
    cue::{Cue, Take},
    music::{Player, Score},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Style {
    #[default]
    Glass,
    Wood,
    Air,
}

impl Style {
    pub const ALL: [Self; 3] = [Self::Glass, Self::Wood, Self::Air];

    /// Its name on the Sound page; lower-cased, its name in the settings file.
    pub fn name(self) -> &'static str {
        match self {
            Self::Glass => "Glass",
            Self::Wood => "Wood",
            Self::Air => "Air",
        }
    }

    pub(crate) fn effect(self, cue: Cue, variation: usize, take: &mut Take) {
        match self {
            Self::Glass => glass::effect(cue, variation, take),
            Self::Wood => wood::effect(cue, variation, take),
            Self::Air => air::effect(cue, variation, take),
        }
    }

    pub(crate) fn score(self, piece: Piece) -> &'static Score {
        match (self, piece) {
            (Self::Glass, Piece::Menu) => &glass::MENU,
            (Self::Glass, Piece::Settings) => &glass::SETTINGS,
            (Self::Wood, Piece::Menu) => &wood::MENU,
            (Self::Wood, Piece::Settings) => &wood::SETTINGS,
            (Self::Air, Piece::Menu) => &air::MENU,
            (Self::Air, Piece::Settings) => &air::SETTINGS,
        }
    }
}

/// The music of a place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece {
    Menu,
    Settings,
}

impl Piece {
    pub fn player(self, style: Style) -> Player {
        Player::new(style.score(self))
    }

    pub fn slot(self) -> Slot {
        match self {
            Self::Menu => Slot::MenuMusic,
            Self::Settings => Slot::SettingsMusic,
        }
    }
}

/// One choice on the Sound page: a piece, an effect, or a pair of effects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Slot {
    MenuMusic,
    SettingsMusic,
    Hover,
    Select,
    Back,
    Toggle,
    Tick,
    Page,
    Edge,
    Preview,
    Start,
    Return,
    Home,
    Dialog,
    Error,
    BuildDone,
    Pad,
}

impl Slot {
    pub const ALL: [Self; 17] = [
        Self::MenuMusic,
        Self::SettingsMusic,
        Self::Hover,
        Self::Select,
        Self::Back,
        Self::Toggle,
        Self::Tick,
        Self::Page,
        Self::Edge,
        Self::Preview,
        Self::Start,
        Self::Return,
        Self::Home,
        Self::Dialog,
        Self::Error,
        Self::BuildDone,
        Self::Pad,
    ];

    /// Its name in the settings file.
    pub fn id(self) -> &'static str {
        match self {
            Self::MenuMusic => "menu_music",
            Self::SettingsMusic => "settings_music",
            Self::Hover => "hover",
            Self::Select => "select",
            Self::Back => "back",
            Self::Toggle => "toggle",
            Self::Tick => "tick",
            Self::Page => "page",
            Self::Edge => "edge",
            Self::Preview => "preview",
            Self::Start => "start",
            Self::Return => "return",
            Self::Home => "home",
            Self::Dialog => "dialog",
            Self::Error => "error",
            Self::BuildDone => "build_done",
            Self::Pad => "controller",
        }
    }

    /// Its name on the Sound page.
    pub fn name(self) -> &'static str {
        match self {
            Self::MenuMusic => "Home menu music",
            Self::SettingsMusic => "Settings music",
            Self::Hover => "Point at something",
            Self::Select => "Select",
            Self::Back => "Back",
            Self::Toggle => "Turn on and off",
            Self::Tick => "Slider step",
            Self::Page => "Page turn",
            Self::Edge => "Last page",
            Self::Preview => "Open a game's page",
            Self::Start => "Start a game",
            Self::Return => "Back from a game",
            Self::Home => "HOME Menu open and close",
            Self::Dialog => "Question",
            Self::Error => "Not available",
            Self::BuildDone => "Game ready",
            Self::Pad => "Controller on and off",
        }
    }

    /// The effects it covers, in the order a preview plays them.
    pub fn cues(self) -> &'static [Cue] {
        match self {
            Self::MenuMusic | Self::SettingsMusic => &[],
            Self::Hover => &[Cue::Hover],
            Self::Select => &[Cue::Select],
            Self::Back => &[Cue::Back],
            Self::Toggle => &[Cue::ToggleOn, Cue::ToggleOff],
            Self::Tick => &[Cue::Tick],
            Self::Page => &[Cue::PageRight, Cue::PageLeft],
            Self::Edge => &[Cue::Edge],
            Self::Preview => &[Cue::Preview],
            Self::Start => &[Cue::Start],
            Self::Return => &[Cue::Return],
            Self::Home => &[Cue::HomeOpen, Cue::HomeClose],
            Self::Dialog => &[Cue::Dialog],
            Self::Error => &[Cue::Error],
            Self::BuildDone => &[Cue::BuildDone],
            Self::Pad => &[Cue::PadOn, Cue::PadOff],
        }
    }

    pub fn of(cue: Cue) -> Self {
        Self::ALL
            .into_iter()
            .find(|slot| slot.cues().contains(&cue))
            .unwrap_or(Self::Select)
    }

    pub fn piece(self) -> Option<Piece> {
        match self {
            Self::MenuMusic => Some(Piece::Menu),
            Self::SettingsMusic => Some(Piece::Settings),
            _ => None,
        }
    }
}

/// The style of every sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Choices([Style; Slot::ALL.len()]);

impl Choices {
    pub fn all(style: Style) -> Self {
        Self([style; Slot::ALL.len()])
    }

    pub fn get(&self, slot: Slot) -> Style {
        self.0[slot as usize]
    }

    pub fn set(&mut self, slot: Slot, style: Style) {
        self.0[slot as usize] = style;
    }

    /// The one style everything uses, if it does.
    pub fn uniform(&self) -> Option<Style> {
        self.0
            .iter()
            .all(|style| *style == self.0[0])
            .then_some(self.0[0])
    }
}
