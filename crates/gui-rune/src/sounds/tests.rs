use super::*;
use crate::host::Navigate;
use crate::menu::State;
use crate::settings::tests::{Files, metal_like, open_with};
use crate::settings::{Offered, Page};
use crate::sound::Message;
use alchemii_ui_sound::{Cue as Sound, Piece, Request};
use rune::{Key, KeyEvent, Runtime};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

type Heard = Rc<RefCell<Vec<Message>>>;

/// The Menu sounds page, open, and what the output is told from here on.
fn page() -> (Arc<Mutex<Files>>, Runtime<State>, Heard) {
    let heard = sound::record();
    let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 2);
    click(&mut rt, "settings-sound");
    click(&mut rt, "settings-sounds");
    crate::design::settle(&mut rt);
    assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::Sounds);
    heard.borrow_mut().clear();
    (files, rt, heard)
}

fn click(rt: &mut Runtime<State>, key: &str) {
    rt.click(key);
    rt.frame(1. / 60.);
}

fn press(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Default::default(),
    });
    crate::design::settle(rt);
}

/// What was asked for, without the settings that go along and the pointer's hovers.
fn asked(heard: &Heard) -> Vec<Request> {
    std::mem::take(&mut *heard.borrow_mut())
        .into_iter()
        .filter_map(|message| match message {
            Message::Ask(Request::Settings(_) | Request::Play(Sound::Hover)) | Message::Rest => {
                None
            }
            Message::Ask(request) => Some(request),
        })
        .collect()
}

fn rect(rt: &Runtime<State>, key: &str) -> [f32; 4] {
    rt.elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{key} isn't drawn"))
        .rect
}

#[test]
fn an_option_plays_alone_is_kept_and_repeats() {
    let (_files, mut rt, heard) = page();
    let air = key(Some(Slot::Hover), Style::Air);
    for _ in 0..2 {
        rt.update(|_, tx| {
            tx.scroll_center(key(Some(Slot::Hover), Style::Air));
        });
        crate::design::settle(&mut rt);
        click(&mut rt, &air);
        assert_eq!(
            asked(&heard),
            [Request::Sample(Slot::Hover, Style::Air)],
            "only the sound picked is heard"
        );
    }
    assert_eq!(sound::levels().choices.get(Slot::Hover), Style::Air);
    // A restart reads the same file.
    sound::reload();
    assert_eq!(sound::levels().choices.get(Slot::Hover), Style::Air);
    assert_eq!(sound::levels().choices.uniform(), None);
    crate::design::settle(&mut rt);
    rt.update(|_, tx| {
        tx.scroll_center(key(None, Style::Wood));
    });
    crate::design::settle(&mut rt);
    click(&mut rt, &key(None, Style::Wood));
    assert_eq!(sound::levels().choices.uniform(), Some(Style::Wood));
    assert_eq!(asked(&heard).len(), 1);
}

#[test]
fn picking_music_plays_it_here_until_the_page_closes() {
    let (_files, mut rt, heard) = page();
    click(&mut rt, &key(Some(Slot::MenuMusic), Style::Wood));
    crate::design::settle(&mut rt);
    let got = asked(&heard);
    assert!(
        matches!(got[..], [Request::Scene(Some(Piece::Menu), _)]),
        "{got:?}"
    );
    click(&mut rt, &key(Some(Slot::SettingsMusic), Style::Air));
    crate::design::settle(&mut rt);
    let got = asked(&heard);
    assert!(
        matches!(got[..], [Request::Scene(Some(Piece::Settings), _)]),
        "{got:?}"
    );
    click(&mut rt, &key(Some(Slot::MenuMusic), Style::Glass));
    asked(&heard);
    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::Sound);
    let got = asked(&heard);
    assert!(got.contains(&Request::Play(Sound::Back)), "{got:?}");
    assert!(
        got.iter()
            .any(|r| matches!(r, Request::Scene(Some(Piece::Settings), _))),
        "{got:?}"
    );
}

#[test]
fn volumes_step_live_down_to_off_and_are_kept() {
    let (_files, mut rt, heard) = page();
    let before = sound::levels();
    click(&mut rt, "sound-music-volume-prev");
    assert_eq!(sound::levels().music, before.music - 10);
    assert_eq!(sound::levels().effects, before.effects);
    assert!(
        heard
            .borrow()
            .contains(&Message::Ask(Request::Settings(sound::levels()))),
        "the output hears of it at once"
    );
    for _ in 0..12 {
        click(&mut rt, "sound-effects-volume-prev");
    }
    assert_eq!(sound::levels().effects, 0);
    asked(&heard);
    click(&mut rt, "sound-effects-volume-prev");
    assert_eq!(asked(&heard), [], "off is silent");
    // Ticks this close together are thinned out by the clock.
    std::thread::sleep(std::time::Duration::from_millis(150));
    click(&mut rt, "sound-effects-volume-next");
    assert_eq!(asked(&heard), [Request::Play(Sound::Tick)]);
    sound::reload();
    assert_eq!(sound::levels().effects, 10);
}

/// The focused control, wherever the list was, is inside the part that shows.
fn focus_shows(rt: &Runtime<State>) -> Option<String> {
    let key = rt.state.focus.focused()?;
    if key.starts_with(PREFIX) {
        let [_, top, _, height] = rect(rt, LIST);
        let [_, y, _, h] = rect(rt, &key);
        assert!(
            y >= top - 1. && y + h <= top + height + 1.,
            "{key} at {y} is outside {top}+{height}"
        );
    }
    Some(key)
}

#[test]
fn keys_and_pads_reach_every_row() {
    let (files, mut rt, heard) = page();
    let last = Slot::Pad.id();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..40 {
        press(&mut rt, Key::Down);
        if let Some(key) = focus_shows(&rt) {
            seen.insert(key);
        }
    }
    for slot in Slot::ALL {
        let row = format!("{PREFIX}{}-", slot.id());
        assert!(
            seen.iter().any(|key| key.starts_with(&row)),
            "{row} was never focused: {seen:?}"
        );
    }
    // Back up with a pad, onto the last row, and choose with it.
    let row = format!("{PREFIX}{last}-");
    for _ in 0..6 {
        if focus_shows(&rt).is_some_and(|key| key.starts_with(&row)) {
            break;
        }
        files.lock().unwrap().pad_steps = vec![Navigate::Up];
        for _ in 0..30 {
            rt.frame(1. / 60.);
        }
    }
    let focused = focus_shows(&rt).unwrap();
    assert!(focused.starts_with(&row), "{focused}");
    asked(&heard);
    files.lock().unwrap().pad_steps = vec![Navigate::Select];
    for _ in 0..30 {
        rt.frame(1. / 60.);
    }
    let got = asked(&heard);
    assert!(
        matches!(got[..], [Request::Sample(Slot::Pad, _)]),
        "{got:?}"
    );
}

#[test]
fn the_wheel_and_the_page_keys_scroll_the_list() {
    let (_files, mut rt, _heard) = page();
    let scrolled = |rt: &Runtime<State>| rt.state.settings.as_ref().unwrap().scrolled;
    assert_eq!(scrolled(&rt), 0.);
    let [x, y, w, h] = rect(&rt, LIST);
    rt.pointer_move(x + w / 2., y + h / 2.);
    rt.wheel(x + w / 2., y + h / 2., -200.);
    crate::design::settle(&mut rt);
    let wheeled = scrolled(&rt);
    assert!(wheeled > 50., "{wheeled}");
    press(&mut rt, Key::PageDown);
    assert!(scrolled(&rt) > wheeled + 100., "{}", scrolled(&rt));
    press(&mut rt, Key::PageUp);
    press(&mut rt, Key::PageUp);
    press(&mut rt, Key::PageUp);
    assert_eq!(scrolled(&rt), 0.);
}

/// The menu's own events ask for their sounds and music, through a whole launch and return.
#[test]
fn the_menu_asks_for_the_right_sounds() {
    use crate::menu::GameWindow;
    let (files, mut rt, heard) = page();
    let to = |rt: &mut Runtime<State>, window: GameWindow| {
        files.lock().unwrap().game_window = window;
        crate::design::settle(rt);
        let mut got = std::mem::take(&mut *heard.borrow_mut());
        // How soon a hover may sound again is wall time, which a busy machine stretches.
        got.retain(|m| !matches!(m, Message::Ask(Request::Play(Sound::Hover))));
        got
    };
    for _ in 0..3 {
        press(&mut rt, Key::Escape);
    }
    let got = asked(&heard);
    assert!(
        got.iter()
            .any(|r| matches!(r, Request::Scene(Some(Piece::Menu), _))),
        "{got:?}"
    );
    rt.update(|s, _| s.open_game(1));
    crate::design::settle(&mut rt);
    assert_eq!(asked(&heard), [Request::Play(Sound::Preview)]);
    rt.click("menu-start");
    let got = to(&mut rt, GameWindow::Booting);
    assert!(
        matches!(
            got[..],
            [
                Message::Ask(Request::Play(Sound::Start)),
                Message::Ask(Request::Scene(None, _))
            ]
        ),
        "music fades with the launch: {got:?}"
    );
    let got = to(&mut rt, GameWindow::Presented);
    assert_eq!(got, [Message::Rest], "the game has the output to itself");
    let got = to(&mut rt, GameWindow::Returning(None));
    assert!(
        matches!(
            got[..],
            [
                Message::Ask(Request::Play(Sound::Return)),
                Message::Ask(Request::Scene(Some(Piece::Menu), _))
            ]
        ),
        "{got:?}"
    );
}

/// `ALCHEMII_DESIGN=<dir>`: the page at a few window shapes.
#[test]
#[ignore]
fn design_sounds() {
    let Some(dir) = crate::design::dir() else {
        return;
    };
    let (_files, mut rt, _heard) = page();
    for (name, w, h) in crate::design::SHAPES {
        rt.set_viewport((w, h), 1.);
        crate::design::capture(&mut rt, &dir, &format!("sounds-{name}"));
    }
    rt.set_viewport((1280., 800.), 1.);
    crate::design::settle(&mut rt);
    for _ in 0..14 {
        press(&mut rt, Key::Down);
    }
    crate::design::capture(&mut rt, &dir, "sounds-scrolled");
}
