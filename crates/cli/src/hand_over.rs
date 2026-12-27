//! What comes after a title that ended: the rules of the main screen (spec 07 sections 2 and 3).
//! With the player's own Wii Menu as the main screen, games go back to it instead of Alchemii's
//! home menu.

use alchemii_gui_rune::main_screen::MainScreen;
use alchemii_runtime::desktop::{HOME_TITLE, SWITCHED_OFF};

/// How a title ended.
#[derive(Clone, Copy, Default)]
pub(crate) struct Ended {
    /// It was the Wii Menu itself.
    pub wii_menu: bool,
    /// The title it asked for.
    pub next: Option<u64>,
    /// It could not start or go on.
    pub failed: bool,
    /// The Wii Menu failed the last time as well, and soon after its start this time.
    pub again: bool,
    /// It got as far as a picture.
    pub shown: bool,
    /// The player chose Alchemii in the Wii Menu's window.
    pub alchemii: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// Alchemii's own home menu.
    Home,
    WiiMenu,
    Title(u64),
    /// The main screen was closed, and Alchemii with it.
    Quit,
}

impl Ended {
    /// Whether the Wii Menu itself went wrong.
    pub fn menu_failed(&self) -> bool {
        self.wii_menu
            // It would only start itself again and again.
            && (self.failed || (self.next == Some(HOME_TITLE) && !self.shown))
    }
}

/// What follows `ended`, and the main screen from then on.
pub(crate) fn after(main: MainScreen, ended: Ended) -> (Next, MainScreen) {
    let stays = |next| (next, main);
    if ended.wii_menu && ended.alchemii || ended.menu_failed() && ended.again {
        return (Next::Home, MainScreen::Alchemii);
    }
    match (ended.next, main) {
        // The player switched the console off. The main screen stays what it is.
        (Some(SWITCHED_OFF), _) => stays(Next::Home),
        // The main screen tells what went wrong.
        (_, MainScreen::WiiMenu) if ended.failed => stays(Next::WiiMenu),
        _ if ended.failed => stays(Next::Home),
        (Some(title), _) if title != HOME_TITLE => stays(Next::Title(title)),
        (_, MainScreen::Alchemii) => stays(Next::Home),
        (None, MainScreen::WiiMenu) if ended.wii_menu => stays(Next::Quit),
        (_, MainScreen::WiiMenu) => stays(Next::WiiMenu),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use MainScreen::{Alchemii, WiiMenu};

    const GAME: u64 = 0x0001_0000_5445_5354;

    #[test]
    fn games_go_back_to_the_main_screen() {
        for next in [None, Some(HOME_TITLE)] {
            let ended = Ended {
                next,
                shown: true,
                ..Ended::default()
            };
            assert_eq!(after(Alchemii, ended), (Next::Home, Alchemii));
            assert_eq!(after(WiiMenu, ended), (Next::WiiMenu, WiiMenu));
        }
        let other = Ended {
            next: Some(GAME),
            shown: true,
            ..Ended::default()
        };
        for main in MainScreen::ALL {
            assert_eq!(after(main, other), (Next::Title(GAME), main));
            // A game that fails says so, and the main screen stays what it was.
            let failed = Ended {
                failed: true,
                ..Ended::default()
            };
            let next = match main {
                Alchemii => Next::Home,
                WiiMenu => Next::WiiMenu,
            };
            assert_eq!(after(main, failed), (next, main));
        }
    }

    #[test]
    fn the_wii_menu_starts_titles_and_closes_the_app_with_its_window() {
        let ended = Ended {
            wii_menu: true,
            shown: true,
            ..Ended::default()
        };
        assert_eq!(after(WiiMenu, ended), (Next::Quit, WiiMenu));
        let next = |title| Ended {
            next: Some(title),
            ..ended
        };
        assert_eq!(after(WiiMenu, next(GAME)), (Next::Title(GAME), WiiMenu));
        assert_eq!(after(WiiMenu, next(HOME_TITLE)), (Next::WiiMenu, WiiMenu));
        assert_eq!(after(WiiMenu, next(SWITCHED_OFF)), (Next::Home, WiiMenu));
    }

    #[test]
    fn choosing_alchemii_or_a_wii_menu_that_fails_twice_leads_to_alchemiis_own() {
        let ended = Ended {
            wii_menu: true,
            next: Some(HOME_TITLE),
            shown: true,
            ..Ended::default()
        };
        let alchemii = Ended {
            alchemii: true,
            ..ended
        };
        assert_eq!(after(WiiMenu, alchemii), (Next::Home, Alchemii));
        for failed in [
            Ended {
                failed: true,
                next: None,
                ..ended
            },
            // It never drew anything and starts over.
            Ended {
                shown: false,
                ..ended
            },
        ] {
            assert_eq!(after(WiiMenu, failed), (Next::WiiMenu, WiiMenu));
            let again = Ended {
                again: true,
                ..failed
            };
            assert_eq!(after(WiiMenu, again), (Next::Home, Alchemii));
        }
    }
}
