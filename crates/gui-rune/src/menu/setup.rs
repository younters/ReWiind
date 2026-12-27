//! The title bar's menu on the home menu, and the dialog that adds the player's own Wii Menu:
//! one question, then the wait for it.

use super::State;
use crate::cue::{self, Cue};
use crate::focus;
use crate::frame;
use crate::glyph::Glyph;
use crate::host::Navigate;
use crate::main_screen::{self, Choice, Choices, Home, MainScreen, Titled, WiiMenu};
use rune::{El, Tx, el};

impl Titled for State {
    fn choices(&self) -> Choices {
        let home = match &self.wii_menu {
            WiiMenu::Ready { .. } => Home::At(MainScreen::Alchemii),
            // The wait goes on in the title bar once its dialog is closed.
            WiiMenu::Installing { progress, .. } => Home::Adding(progress.map_or_else(
                || "Adding the Wii Menu…".to_owned(),
                |progress| format!("Adding the Wii Menu {:.0}%", progress * 100.),
            )),
            _ => Home::Add,
        };
        Choices {
            home: self.menu.offers_wii_menu().then_some(home),
            guest: self.menu.offers_guest_home().then_some(self.guest_home),
        }
    }

    fn title_open(&self) -> bool {
        self.title_open
    }

    fn choose(&mut self, choice: Choice, _: &mut Tx) {
        match choice {
            Choice::Open => {
                match self.menu.controls() {
                    Ok(controls) => self.guest_home = controls.guest_home,
                    Err(error) => return self.fail(error),
                }
                self.title_open = true;
                main_screen::focus_on(self, true);
            }
            Choice::Close => {
                self.title_open = false;
                main_screen::focus_on(self, false);
            }
            // It is this one.
            Choice::Home(MainScreen::Alchemii) => self.title_open = false,
            Choice::Home(MainScreen::WiiMenu) | Choice::Add => {
                self.title_open = false;
                add(self);
            }
            Choice::Guest(guest) => {
                let saved = self.menu.controls().and_then(|mut controls| {
                    controls.guest_home = guest;
                    self.menu.save_controls(&controls)
                });
                match saved {
                    Ok(()) => self.guest_home = guest,
                    Err(error) => {
                        self.title_open = false;
                        self.fail(error);
                    }
                }
            }
        }
    }
}

/// Opens the Wii Menu, or the dialog that sets it up. Nothing is looked for before the player
/// has said where.
fn add(s: &mut State) {
    if let WiiMenu::Ready { key } = &s.wii_menu {
        let key = key.clone();
        go(s, key);
        return;
    }
    if s.wii_menu == WiiMenu::Installed {
        install(s);
    }
    s.setting_up = true;
    s.focus.put(None);
    cue::play(Cue::Dialog);
}

/// The Wii Menu takes over as the main screen.
fn go(s: &mut State, key: String) {
    s.setting_up = false;
    if let Err(error) = s.menu.choose_main_screen(MainScreen::WiiMenu) {
        s.fail(error);
        return;
    }
    s.start_key(key);
}

fn close(s: &mut State) {
    s.setting_up = false;
    // An installation goes on; anything else starts over the next time.
    if !matches!(s.wii_menu, WiiMenu::Installing { .. }) {
        look(s, None);
    }
    s.focus.put(Some("title-menu"));
    cue::play(Cue::Back);
}

fn install(s: &mut State) {
    s.wii_menu = match s.menu.install_wii_menu() {
        Ok(()) => WiiMenu::Installing {
            stage: "Reading disc".into(),
            progress: None,
        },
        Err(reason) => WiiMenu::Failed {
            reason,
            installed: false,
        },
    };
    s.focus.put(None);
}

/// Looks in the place the player chose, or no longer.
fn look(s: &mut State, place: Option<std::path::PathBuf>) {
    s.wii_menu = match place {
        Some(_) => WiiMenu::Looking,
        None => WiiMenu::Unknown,
    };
    s.menu.find_wii_menu(place);
    s.focus.put(None);
}

/// Follows the search and the installation. True when something shows differently.
pub(super) fn follow(s: &mut State) -> bool {
    if !s.menu.offers_wii_menu() {
        return false;
    }
    let now = s.menu.wii_menu();
    if now == s.wii_menu {
        return false;
    }
    s.wii_menu = now;
    // Whoever waited for it gets it; after that it only waits in the title bar.
    if s.setting_up
        && !s.running
        && let WiiMenu::Ready { key } = &s.wii_menu
    {
        let key = key.clone();
        go(s, key);
    }
    true
}

pub(super) fn navigate(s: &mut State, step: Navigate, tx: &mut Tx) {
    match step {
        Navigate::Back => close(s),
        Navigate::PageLeft | Navigate::PageRight | Navigate::Menu => {}
        step => {
            focus::navigate(s, step, tx);
        }
    }
}

fn choose_disc(s: &mut State, tx: &mut Tx) {
    let extensions: Vec<&str> = s.menu.extensions().to_vec();
    let options = rune::FileDialogOptions {
        title: "Choose a Wii disc".into(),
        ..Default::default()
    }
    .filter("Wii discs", &extensions);
    tx.open_files(options, |s: &mut State, result, _| {
        let file = result.map(|files| files.and_then(|files| files.into_iter().next()));
        chosen(s, file.map_err(|error| error.to_string()));
    });
}

fn choose_folder(_: &mut State, tx: &mut Tx) {
    let options = rune::FileDialogOptions {
        title: "Choose the folder with your Wii discs".into(),
        ..Default::default()
    };
    tx.open_folder(options, |s: &mut State, result, _| {
        chosen(s, result.map_err(|error| error.to_string()));
    });
}

/// What the picker came back with. Cancelling it changes nothing.
fn chosen(s: &mut State, place: Result<Option<std::path::PathBuf>, String>) {
    match place {
        // The dialog may be closed by now.
        Ok(Some(place)) if s.setting_up => look(s, Some(place)),
        Ok(_) => {}
        Err(error) => s.note(error),
    }
}

pub(super) fn dialog(s: &State, w: f32, h: f32, u: f32) -> El {
    let away = |name| -> frame::Answer<'_, State> {
        ("setup-close".into(), name, Box::new(|s, _| close(s)))
    };
    let ask = |title: &str, text: &str, yes: frame::Answer<'_, State>| {
        let no = away("Cancel");
        frame::question(s, [w, h], u, (Glyph::Channels, title, text), [no, yes])
    };
    let tell = |title: &str, text: &str, name| {
        let answers = [away(name)];
        frame::question(s, [w, h], u, (Glyph::Channels, title, text), answers)
    };
    let place = |title: &str, text: &str| {
        let answers: [frame::Answer<'_, State>; 3] = [
            away("Cancel"),
            ("setup-folder".into(), "Folder…", Box::new(choose_folder)),
            ("setup-disc".into(), "Disc file…", Box::new(choose_disc)),
        ];
        frame::question(s, [w, h], u, (Glyph::Channels, title, text), answers)
    };
    match &s.wii_menu {
        WiiMenu::Unknown => place(
            "Where is your Wii Menu?",
            "Many Wii discs carry it. Choose the file of one, or a folder with your discs.",
        ),
        WiiMenu::Looking => tell(
            "Looking for the Wii Menu…",
            "Alchemii looks in the place you chose.",
            "Cancel",
        ),
        WiiMenu::Found { disc, note } => ask(
            "Add the Wii Menu?",
            &format!("It comes from your disc {disc}. {note}This takes a few minutes."),
            ("setup-install".into(), "Add", Box::new(|s, _| install(s))),
        ),
        WiiMenu::Missing => place(
            "There is no Wii Menu there",
            "Many later Wii discs carry it. Choose another disc file or folder.",
        ),
        WiiMenu::Installing { stage, progress } => {
            let far = progress.map_or_else(String::new, |far| format!(" {:.0}%", far * 100.));
            // Some stages name their own progress.
            let far = if stage.ends_with('%') { "" } else { &far };
            tell(
                "Adding the Wii Menu",
                &format!("{stage}{far}. It opens when it is ready."),
                "Hide",
            )
        }
        WiiMenu::Failed {
            reason,
            installed: true,
        } => ask(
            "The Wii Menu couldn't be added",
            reason,
            (
                "setup-again".into(),
                "Try again",
                Box::new(|s, _| install(s)),
            ),
        ),
        WiiMenu::Failed { reason, .. } => place("The Wii Menu couldn't be added", reason),
        // It is starting.
        WiiMenu::Installed | WiiMenu::Ready { .. } => el(),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::settings::Offered;
    use crate::settings::tests::{Files, metal_like, open_with};
    use rune::{Key, KeyEvent, Runtime};
    use std::sync::{Arc, Mutex};

    fn menu(wii_menu: WiiMenu) -> (Arc<Mutex<Files>>, Runtime<State>) {
        let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 40);
        {
            let mut files = files.lock().unwrap();
            files.wii_menu = Some(wii_menu);
            files.controls = Some(Default::default());
        }
        press(&mut rt, Key::Escape);
        crate::design::settle(&mut rt);
        (files, rt)
    }

    /// Opens the title bar's menu and presses the line `key` in it.
    fn pick(rt: &mut Runtime<State>, key: &str) {
        rt.click("title-menu");
        rt.frame(1. / 60.);
        rt.click(key);
        rt.frame(1. / 60.);
    }

    fn press(rt: &mut Runtime<State>, key: Key) {
        rt.key(KeyEvent {
            key,
            mods: Default::default(),
        });
        rt.frame(1. / 60.);
    }

    fn set(files: &Mutex<Files>, rt: &mut Runtime<State>, to: WiiMenu) {
        files.lock().unwrap().wii_menu = Some(to);
        for _ in 0..20 {
            rt.frame(1. / 60.);
        }
    }

    fn asked(files: &Mutex<Files>) -> Vec<String> {
        std::mem::take(&mut files.lock().unwrap().wii_menu_asked)
    }

    fn ready() -> WiiMenu {
        WiiMenu::Ready {
            key: "wii-menu".into(),
        }
    }

    /// What the picker gives, as `chosen` gets it.
    fn picked(rt: &mut Runtime<State>, place: Option<&str>) {
        let place = place.map(Into::into);
        rt.update(|s, _| chosen(s, Ok(place)));
        rt.frame(1. / 60.);
    }

    #[test]
    fn the_wii_menu_is_looked_for_only_where_the_player_says_and_then_opens() {
        let (files, mut rt) = menu(WiiMenu::Unknown);
        pick(&mut rt, "title-home-add");
        assert!(rt.state.setting_up);
        assert!(rt.find("setup-disc").is_some() && rt.find("setup-folder").is_some());
        picked(&mut rt, None);
        assert!(rt.state.setting_up && rt.find("setup-disc").is_some());
        assert!(asked(&files).is_empty(), "nothing is looked for yet");
        picked(&mut rt, Some("/discs"));
        assert_eq!(asked(&files), ["find /discs"]);
        // Nothing there: another place.
        set(&files, &mut rt, WiiMenu::Missing);
        assert!(rt.find("setup-folder").is_some());
        picked(&mut rt, Some("/discs/a.iso"));
        assert_eq!(asked(&files), ["find /discs/a.iso"]);
        set(
            &files,
            &mut rt,
            WiiMenu::Found {
                disc: "Harbour Lights".into(),
                note: String::new(),
            },
        );
        assert!(asked(&files).is_empty(), "it is not installed unasked");
        rt.click("setup-install");
        rt.frame(1. / 60.);
        assert_eq!(asked(&files), ["install"]);
        set(&files, &mut rt, ready());
        assert_eq!(asked(&files), ["choose Wii"]);
        assert!(!rt.state.setting_up);
        for _ in 0..60 {
            rt.frame(1. / 60.);
        }
        assert_eq!(files.lock().unwrap().played, ["wii-menu"]);
    }

    /// Saying no at any point leaves the question where the Wii Menu is for the next time.
    #[test]
    fn cancelling_starts_over_and_a_late_picker_changes_nothing() {
        let (files, mut rt) = menu(WiiMenu::Unknown);
        pick(&mut rt, "title-home-add");
        picked(&mut rt, Some("/discs"));
        press(&mut rt, Key::Escape);
        assert!(!rt.state.setting_up);
        assert_eq!(asked(&files), ["find /discs", "forget"]);
        picked(&mut rt, Some("/late"));
        assert!(asked(&files).is_empty());
        pick(&mut rt, "title-home-add");
        assert!(rt.find("setup-disc").is_some());
    }

    /// An update of the app may ask for a new build of the one that is there.
    #[test]
    fn an_installed_wii_menu_is_built_without_asking_where_it_is() {
        let (files, mut rt) = menu(WiiMenu::Installed);
        pick(&mut rt, "title-home-add");
        assert_eq!(asked(&files), ["install"]);
        assert!(rt.find("setup-disc").is_none());
        let failed = WiiMenu::Failed {
            reason: "Its build failed.".into(),
            installed: true,
        };
        set(&files, &mut rt, failed);
        rt.click("setup-again");
        assert_eq!(asked(&files), ["install"]);
    }

    /// Who doesn't wait isn't pulled out of what they do.
    #[test]
    fn a_wii_menu_set_up_in_the_background_waits_to_be_chosen() {
        let (files, mut rt) = menu(WiiMenu::Missing);
        pick(&mut rt, "title-home-add");
        set(
            &files,
            &mut rt,
            WiiMenu::Installing {
                stage: "Finding code".into(),
                progress: None,
            },
        );
        press(&mut rt, Key::Escape);
        assert!(!rt.state.setting_up);
        asked(&files);
        set(&files, &mut rt, ready());
        assert_eq!(asked(&files), Vec::<String>::new());
        assert!(files.lock().unwrap().played.is_empty());
        pick(&mut rt, "title-home-wii");
        assert_eq!(asked(&files), ["choose Wii"]);
    }

    /// The keys move as a pad does.
    #[test]
    fn keys_reach_the_menu_and_only_what_is_open_over_the_tiles() {
        let (_files, mut rt) = menu(WiiMenu::Missing);
        rt.state.focus.show("slot3");
        press(&mut rt, Key::Up);
        assert_eq!(rt.state.focus.focused().as_deref(), Some("title-menu"));
        press(&mut rt, Key::Enter);
        assert!(rt.state.title_open);
        assert_eq!(
            rt.state.focus.focused().as_deref(),
            Some("title-home-alchemii")
        );
        let page = rt.state.page();
        for key in [Key::PageDown, Key::Right, Key::Down, Key::Down] {
            press(&mut rt, key);
            assert!(rt.state.focus.focused().unwrap().starts_with("title-"));
        }
        assert_eq!(rt.state.page(), page);
        press(&mut rt, Key::Escape);
        assert!(!rt.state.title_open);
        assert_eq!(rt.state.focus.focused().as_deref(), Some("title-menu"));
        // The dialog has the keys to itself as well.
        pick(&mut rt, "title-home-add");
        assert!(rt.state.setting_up && !rt.state.title_open);
        press(&mut rt, Key::Right);
        assert!(rt.state.focus.focused().unwrap().starts_with("setup-"));
        press(&mut rt, Key::Escape);
        assert!(!rt.state.setting_up);
    }

    /// A Remote's or a phone's pointer.
    #[test]
    fn a_pointer_reaches_the_menu() {
        let (_files, mut rt) = menu(WiiMenu::Missing);
        let [x, y, w, h] = rt.state.focus.rect("title-menu").unwrap();
        let at = [(x + w / 2.) / 1280., (y + h / 2.) / 800.];
        let now = std::time::Instant::now();
        rt.update(|s, _| {
            s.focus.point(None, now);
            s.focus.point(Some(at), now);
        });
        assert_eq!(rt.state.focus.focused().as_deref(), Some("title-menu"));
    }

    /// The two choices have nothing to do with each other, and the HOME one is saved at once.
    #[test]
    fn the_home_menu_of_games_is_chosen_without_a_wii_menu() {
        let (files, mut rt) = menu(WiiMenu::Missing);
        pick(&mut rt, "title-guest-wii");
        let guest = || files.lock().unwrap().controls.as_ref().unwrap().guest_home;
        assert!(
            guest() && rt.state.title_open,
            "it stays open to show the mark"
        );
        rt.click("title-guest-alchemii");
        assert!(!guest());
        // A press beside it closes it.
        rt.click("title-away");
        assert!(!rt.state.title_open);
        assert!(asked(&files).is_empty());
    }

    /// The title bar moves the window on every page, and never from a control on it.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_title_bar_drags_the_window_except_on_its_controls() {
        let (files, mut rt) = menu(WiiMenu::Missing);
        let drags = |rt: &mut Runtime<State>, x: f32, y: f32| {
            rt.pointer_down(x, y);
            let action = rt.take_titlebar_action();
            // Let go elsewhere, so that nothing is chosen.
            rt.pointer_move(640., 5000.);
            rt.pointer_up(640., 5000.);
            rt.frame(1.);
            action == Some(rune::TitlebarAction::Drag)
        };
        assert!(drags(&mut rt, 200., 10.) && drags(&mut rt, 900., 25.));
        let (x, y) = rt.find("title-menu").unwrap();
        assert!(!drags(&mut rt, x, y));
        pick(&mut rt, "title-home-add");
        assert!(drags(&mut rt, 200., 10.), "over the dialog");
        press(&mut rt, Key::Escape);
        rt.update(|s, _| s.open_game(1));
        crate::design::settle(&mut rt);
        assert!(drags(&mut rt, 200., 10.), "on a game's page");
        press(&mut rt, Key::Escape);
        rt.click("options");
        crate::design::settle(&mut rt);
        assert!(drags(&mut rt, 640., 6.), "on the options");
        drop(files);
    }

    #[test]
    fn without_a_wii_menu_only_the_home_menu_of_games_is_offered() {
        let (files, mut rt) = menu(WiiMenu::Unknown);
        files.lock().unwrap().wii_menu = None;
        rt.invalidate();
        rt.frame(1. / 60.);
        rt.click("title-menu");
        rt.frame(1. / 60.);
        assert!(rt.find("title-guest-wii").is_some());
        assert!(rt.find("title-home-alchemii").is_none());
        assert!(rt.find("title-home-add").is_none());
        drop(files);
    }
}
