//! How the shell feels, checked and captured in-process: window shapes, paging, the hand,
//! cues and rest.

use super::State;
use crate::cue::{self, Cue};
use crate::design::{SHAPES, buttons_fit};
use crate::host::dsu::DsuServerConfig;
use crate::pointer::{self, Look};
use crate::settings::Offered;
use crate::settings::tests::{Files, metal_like, open_with};
use crate::theme::{self, Accent, Appearance};
use crate::tokens::motion;
use alchemii_gui::controls::Controls;
use rune::{GesturePhase, Key, KeyEvent, Runtime, WheelEvent};
use std::sync::{Arc, Mutex};

fn menu(games: usize) -> (Arc<Mutex<Files>>, Runtime<State>) {
    let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, games);
    files.lock().unwrap().dsu = vec![DsuServerConfig::default()];
    files.lock().unwrap().controls = Some(Controls::default());
    files.lock().unwrap().records = std::env::var_os("ALCHEMII_DESIGN_RECORD").map(|_| Ok(()));
    press(&mut rt, Key::Escape);
    crate::design::settle(&mut rt);
    (files, rt)
}

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Default::default(),
    });
    rt.frame(1. / 60.);
}

/// Every screen at every window shape: `ALCHEMII_DESIGN=<dir> ALCHEMII_SHAPE=<name>`.
#[test]
#[ignore]
fn design_shapes() {
    let Some(dir) = crate::design::dir() else {
        return;
    };
    let only = std::env::var("ALCHEMII_SHAPE").ok();
    for (name, w, h) in SHAPES {
        if only.as_deref().is_some_and(|only| only != name) {
            continue;
        }
        for (theme, appearance) in [("light", Appearance::Light), ("dark", Appearance::Dark)] {
            theme::choose(appearance, Accent::Blue).unwrap();
            let (_files, mut rt) = menu(40);
            rt.set_viewport((w, h), 1.);
            let shot = |rt: &mut Runtime<State>, screen: &str| {
                crate::design::capture(rt, &dir, &format!("{screen}-{name}-{theme}"));
            };
            shot(&mut rt, "home");
            rt.update(|s, _| s.turn(true));
            shot(&mut rt, "second");
            rt.update(|s, _| s.go_to_page(0));
            crate::design::settle(&mut rt);
            press(&mut rt, Key::Down);
            press(&mut rt, Key::Right);
            shot(&mut rt, "focus");
            rt.update(|s, _| s.open_game(2));
            shot(&mut rt, "game");
            press(&mut rt, Key::Escape);
            rt.click("options");
            shot(&mut rt, "options");
            rt.click("settings-controls");
            shot(&mut rt, "controllers");
            press(&mut rt, Key::Escape);
            rt.click("settings-display");
            shot(&mut rt, "display");
            press(&mut rt, Key::Escape);
            press(&mut rt, Key::Escape);
            rt.click("mail");
            shot(&mut rt, "messages");
        }
        theme::choose(Appearance::Auto, Accent::Blue).unwrap();
    }
}

/// A film of the moving parts and the hand, for `ALCHEMII_DESIGN=<dir>`.
#[test]
#[ignore]
fn design_feel() {
    let Some(dir) = crate::design::dir() else {
        return;
    };
    let (_files, mut rt) = menu(40);
    #[cfg(target_os = "macos")]
    let hand = |rt: &mut Runtime<State>, x: f32, y: f32| {
        rt.update(|s, tx| {
            let event = rune::WindowEvent::PointerMoved {
                x,
                y,
                physical_x: f64::from(x) * 2.,
                physical_y: f64::from(y) * 2.,
                mods: Default::default(),
            };
            s.hand.event(&event, tx);
        });
    };
    #[cfg(not(target_os = "macos"))]
    let hand = |_: &mut Runtime<State>, _: f32, _: f32| {};
    rt.pointer_move(640., 30.);
    hand(&mut rt, 640., 30.);
    crate::design::capture(&mut rt, &dir, "hand-rest");
    let (x, y) = rt.find("slot6").unwrap();
    rt.pointer_move(x, y);
    hand(&mut rt, x, y);
    crate::design::capture(&mut rt, &dir, "hand-hover");
    rt.pointer_down(x, y);
    crate::design::capture(&mut rt, &dir, "hand-press");
    // Away before letting go: the tile isn't pressed.
    rt.pointer_move(640., 5.);
    rt.pointer_up(640., 5.);
    rt.pointer_leave();
    #[cfg(target_os = "macos")]
    rt.update(|s, tx| s.hand.leave(tx));
    crate::design::settle(&mut rt);
    rt.update(|s, tx| {
        tx.animated();
        s.turn(true);
    });
    crate::design::sequence(&mut rt, &dir, "page");
    rt.update(|s, tx| {
        tx.animated();
        s.open_game(14);
    });
    crate::design::sequence(&mut rt, &dir, "preview");
    press(&mut rt, Key::Escape);
    crate::design::sequence(&mut rt, &dir, "back");
}

fn swipe(dx: f32, dy: f32) -> WheelEvent {
    WheelEvent::new(dx, dy).precise(true)
}

fn wheel(rt: &mut Runtime<State>, event: WheelEvent) {
    rt.wheel_event(event.at(640., 300.));
    rt.frame(1. / 120.);
}

fn rect(rt: &Runtime<State>, key: &str) -> [f32; 4] {
    let all = rt.elements();
    let found = all
        .iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting);
    found.unwrap_or_else(|| panic!("no {key}")).rect
}

#[test]
fn every_screen_fits_every_window_shape() {
    for (name, w, h) in SHAPES {
        let (_files, mut rt) = menu(40);
        rt.set_viewport((w, h), 1.);
        rt.pointer_leave();
        crate::design::settle(&mut rt);
        let check = |rt: &mut Runtime<State>, screen: &str| {
            rt.pointer_leave();
            crate::design::settle(rt);
            buttons_fit(rt, w, h, &format!("{screen} at {name}"));
        };
        check(&mut rt, "home");
        // The neighbour's slice is a clear part of a tile and never under the arrow.
        let (slice, arrow) = (rect(&rt, "next-slice"), rect(&rt, "next-page"));
        let tile = rect(&rt, "slot0")[2];
        assert!(
            slice[2] > tile * 0.15 && slice[2] < tile,
            "{name}: slice {slice:?}"
        );
        assert!(
            arrow[0] + arrow[2] <= slice[0],
            "{name}: {arrow:?} {slice:?}"
        );
        assert!((slice[0] + slice[2] - w).abs() < 1.);
        rt.update(|s, _| s.turn(true));
        check(&mut rt, "second page");
        rt.update(|s, _| s.go_to_page(s.pages() - 1));
        check(&mut rt, "last page");
        assert!(
            !rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("next-slice") && !e.exiting)
        );
        rt.update(|s, _| s.open_game(2));
        check(&mut rt, "game");
        press(&mut rt, Key::Escape);
        rt.click("options");
        check(&mut rt, "options");
        for key in ["settings-display", "settings-sound", "settings-controls"] {
            rt.click(key);
            check(&mut rt, key);
            press(&mut rt, Key::Escape);
        }
        press(&mut rt, Key::Escape);
        rt.click("mail");
        check(&mut rt, "messages");
        rt.update(|s, _| s.open_panel(crate::panels::Kind::Log));
        check(&mut rt, "log");
    }
}

/// The hand answers each kind of control on enter, press and leave.
#[test]
fn the_hand_changes_over_everything_selectable() {
    let (_files, mut rt) = menu(40);
    let check = |rt: &mut Runtime<State>, key: &str| {
        rt.pointer_leave();
        rt.frame(1. / 60.);
        assert_eq!(pointer::look(), Look::Point, "before {key}");
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("no {key}"));
        rt.pointer_move(x, y);
        rt.frame(1. / 60.);
        assert_eq!(pointer::look(), Look::Select, "over {key}");
        assert_eq!(rt.cursor(), crate::art::SELECT, "over {key}");
        rt.pointer_down(x, y);
        rt.frame(1. / 60.);
        assert_eq!(pointer::look(), Look::Press, "holding {key}");
        // Off it before letting go: nothing is pressed.
        rt.pointer_move(640., 4.);
        rt.pointer_up(640., 4.);
        rt.frame(1. / 60.);
        assert_eq!(pointer::look(), Look::Point, "after {key}");
        assert_eq!(rt.cursor(), crate::art::NORMAL, "after {key}");
    };
    for key in [
        "slot0",
        "slot5",
        "next-page",
        "next-slice",
        "options",
        "mail",
        "folders",
        "dot-1",
    ] {
        check(&mut rt, key);
    }
    rt.update(|s, _| s.open_game(2));
    crate::design::settle(&mut rt);
    check(&mut rt, "menu-start");
    press(&mut rt, Key::Escape);
    rt.click("options");
    crate::design::settle(&mut rt);
    check(&mut rt, "settings-display");
    check(&mut rt, "settings-appearance-dark");
    rt.click("settings-controls");
    crate::design::settle(&mut rt);
    check(&mut rt, "port-remote-1");
    press(&mut rt, Key::Escape);
    rt.click("settings-display");
    crate::design::settle(&mut rt);
    let steps: Vec<String> = rt
        .elements()
        .iter()
        .filter(|e| e.role == "button" && !e.exiting)
        .filter_map(|e| e.key.clone())
        .collect();
    assert!(steps.len() > 6, "{steps:?}");
    for key in steps {
        check(&mut rt, &key);
    }
}

/// The system's cursor shows where the window is dragged or resized, not the hand.
#[cfg(target_os = "macos")]
#[test]
fn the_hand_gives_way_to_the_window_frame() {
    let (_files, mut rt) = menu(4);
    let mut at = |x: f32, y: f32| {
        rt.pointer_move(x, y);
        let event = rune::WindowEvent::PointerMoved {
            x,
            y,
            physical_x: f64::from(x) * 2.,
            physical_y: f64::from(y) * 2.,
            mods: Default::default(),
        };
        rt.update(|s, tx| {
            s.hand.event(&event, tx);
        });
        rt.frame(1. / 60.);
        rt.cursor()
    };
    for (x, y) in [(640., 12.), (2., 400.), (1278., 400.), (640., 798.)] {
        assert_eq!(at(640., 400.), rune::Cursor::Hidden);
        assert_eq!(at(x, y), rune::Cursor::Default, "{x}, {y}");
    }
}

#[test]
fn empty_slots_leave_the_hand_alone_and_a_vanished_control_lets_go() {
    let (_files, mut rt) = menu(3);
    let [x, y, w, h] = rect(&rt, "slot8");
    rt.pointer_move(x + w / 2., y + h / 2.);
    rt.frame(1. / 60.);
    assert_eq!(pointer::look(), Look::Point);
    assert_eq!(rt.cursor(), crate::art::NORMAL);
    // The page slides away under a still pointer: the hand follows what is there.
    let (x, y) = rt.find("slot2").unwrap();
    rt.pointer_move(x, y);
    rt.frame(1. / 60.);
    assert_eq!(pointer::look(), Look::Select);
    press(&mut rt, Key::PageDown);
    crate::design::settle(&mut rt);
    assert_eq!(pointer::look(), Look::Point);
}

#[test]
fn one_gesture_turns_one_page_with_or_without_phases() {
    let (_files, mut rt) = menu(60);
    let mut time = 1.;
    let mut at = |step: f64| {
        time += step;
        Some(time)
    };
    // A trackpad swipe down with its momentum.
    wheel(
        &mut rt,
        swipe(0., -2.).phase(GesturePhase::Began).time(at(0.)),
    );
    for _ in 0..12 {
        wheel(&mut rt, swipe(0., -14.).time(at(0.008)));
    }
    wheel(
        &mut rt,
        swipe(0., 0.).phase(GesturePhase::Ended).time(at(0.008)),
    );
    for n in 0..40 {
        wheel(
            &mut rt,
            swipe(0., n as f32 - 40.).momentum(true).time(at(0.008)),
        );
    }
    assert_eq!(rt.state.page(), 1);
    // Sideways, the page follows the fingers and settles on the next one.
    wheel(
        &mut rt,
        swipe(-2., 0.).phase(GesturePhase::Began).time(at(1.)),
    );
    for _ in 0..20 {
        wheel(&mut rt, swipe(-20., 1.).time(at(0.008)));
    }
    assert!(rt.state.pager.held && rt.state.pager.drag < -300.);
    assert_eq!(rt.state.page(), 1);
    wheel(
        &mut rt,
        swipe(0., 0.).phase(GesturePhase::Ended).time(at(0.008)),
    );
    assert_eq!((rt.state.page(), rt.state.pager.drag), (2, 0.));
    // The browser: bare deltas, momentum and all, then small nudges.
    for n in 0..60 {
        wheel(&mut rt, swipe(0., n as f32 - 60.).time(at(0.016)));
    }
    assert_eq!(rt.state.page(), 3);
    for _ in 0..8 {
        wheel(&mut rt, swipe(0., 12.).time(at(0.3)));
    }
    assert_eq!(rt.state.page(), 3, "slow separate nudges don't add up");
}

#[test]
fn a_swipe_turns_the_page_and_presses_nothing_and_a_click_still_opens() {
    let (_files, mut rt) = menu(40);
    let heard = cue::record();
    let (x, y) = rt.find("slot6").unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    for n in 1..=20 {
        rt.pointer_move(x - n as f32 * 18., y);
        rt.frame(1. / 60.);
    }
    assert!(rt.state.pager.drag < -200., "{}", rt.state.pager.drag);
    rt.pointer_up(x - 360., y);
    rt.frame(1. / 60.);
    assert_eq!(rt.state.page(), 1);
    assert!(!rt.state.handoff.busy(), "the tile was pressed");
    assert!(
        !heard.borrow().contains(&Cue::Press),
        "{:?}",
        heard.borrow()
    );
    // A turn doesn't wait for the slide to end, and a click lands on what is now there.
    rt.update(|s, _| s.turn(false));
    crate::design::settle(&mut rt);
    rt.click("slot6");
    rt.frame(1. / 60.);
    assert!(rt.state.handoff.busy());
}

#[test]
fn every_event_plays_its_cue() {
    let (_files, mut rt) = menu(40);
    let heard = cue::record();
    let expect = |rt: &mut Runtime<State>, cue: Cue| {
        rt.frame(1. / 60.);
        let got = std::mem::take(&mut *heard.borrow_mut());
        assert!(got.contains(&cue), "{cue:?} missing from {got:?}");
        assert!(
            got.iter().filter(|c| **c != Cue::Hover).count() <= 1,
            "{got:?}"
        );
    };
    let (x, y) = rt.find("slot3").unwrap();
    rt.pointer_move(x, y);
    expect(&mut rt, Cue::Hover);
    press(&mut rt, Key::PageDown);
    expect(&mut rt, Cue::Page { forward: true });
    press(&mut rt, Key::PageUp);
    expect(&mut rt, Cue::Page { forward: false });
    press(&mut rt, Key::PageUp);
    expect(&mut rt, Cue::Edge { forward: false });
    rt.click("options");
    expect(&mut rt, Cue::Screen);
    rt.click("settings-display");
    expect(&mut rt, Cue::Screen);
    press(&mut rt, Key::Escape);
    expect(&mut rt, Cue::Back);
    press(&mut rt, Key::Escape);
    expect(&mut rt, Cue::Back);
    rt.update(|s, _| s.open_panel(crate::panels::Kind::Log));
    expect(&mut rt, Cue::Dialog);
}

#[test]
fn a_resize_moves_nothing_and_keeps_the_open_games() {
    let (_files, mut rt) = menu(60);
    rt.update(|s, _| s.go_to_page(2));
    crate::design::settle(&mut rt);
    let first = 2 * rt.state.pager.grid.get().per_page();
    for (_, w, h) in SHAPES {
        rt.set_viewport((w, h), 1.);
        rt.frame(1. / 60.);
        let grid = rt.state.pager.grid.get();
        let open = rt.state.page() * grid.per_page();
        let before = rect(&rt, &format!("slot{open}"));
        assert_eq!(before[0], grid.slot(0)[0], "the page is in place at once");
        crate::design::settle(&mut rt);
        assert_eq!(before, rect(&rt, &format!("slot{open}")), "nothing slid");
    }
    assert!(rt.state.page() * rt.state.pager.grid.get().per_page() <= first);
}

#[test]
fn a_resting_menu_draws_nothing_and_reduced_motion_never_slides() {
    let (_files, mut rt) = menu(40);
    let (x, y) = rt.find("slot3").unwrap();
    rt.pointer_move(x, y);
    press(&mut rt, Key::PageDown);
    press(&mut rt, Key::PageUp);
    press(&mut rt, Key::PageUp);
    for _ in 0..180 {
        rt.frame(1. / 120.);
    }
    let drawn = (0..240).filter(|_| rt.frame(1. / 120.)).count();
    assert!(drawn <= 4, "{drawn} redraws at rest");
    crate::theme::save_reduced(true).unwrap();
    let (_files, mut rt) = menu(40);
    press(&mut rt, Key::PageDown);
    let grid = rt.state.pager.grid.get();
    let slot = format!("slot{}", grid.per_page());
    assert_eq!(rect(&rt, &slot)[0], grid.slot(0)[0]);
    press(&mut rt, Key::PageUp);
    press(&mut rt, Key::PageUp);
    assert_eq!(rect(&rt, "slot0")[0], grid.slot(0)[0]);
    assert!(motion::reduced());
    crate::theme::save_reduced(false).unwrap();
}

/// The time and the date share the window's centre by what shows, at any hour and shape, and
/// the time stays where it is from one minute to the next.
#[test]
fn the_clock_is_centred_by_what_shows() {
    /// The first and last column with ink, within `rows`.
    fn ink(rt: &mut Runtime<State>, rows: [f32; 2]) -> [f32; 2] {
        let pixels = rt.capture_subtree_pixels("clock").expect("capture");
        let (w, h, rgba) = pixels.to_rgba().expect("pixels");
        let lit = |x: usize| {
            (rows[0] as usize..(rows[1] as usize).min(h as usize))
                .any(|y| rgba[(y * w as usize + x) * 4 + 3] > 120)
        };
        let columns: Vec<usize> = (0..w as usize).filter(|&x| lit(x)).collect();
        [columns[0] as f32, *columns.last().unwrap() as f32 + 1.]
    }
    const DAY: u64 = 1_797_724_800;
    for (name, w, h) in SHAPES {
        let (_files, mut rt) = menu(4);
        rt.set_viewport((w, h), 1.);
        let mut hour_left = None;
        // 12-hour and 24-hour: 1:05, 1:38, 7:11, 10:08, 12:59, 15:21, 0:00.
        for full in [false, true] {
            for (hour, minute) in [
                (1, 5),
                (1, 38),
                (7, 11),
                (10, 8),
                (12, 59),
                (15, 21),
                (0, 0),
            ] {
                crate::clock::FIXED.set(Some(DAY + hour * 3600 + minute * 60));
                crate::clock::FULL.set(full);
                rt.invalidate();
                crate::design::settle(&mut rt);
                let u = rt.state.pager.grid.get().u;
                let [left, right] = ink(&mut rt, [0., 66. * u]);
                let off = (left + right) / 2. - w / 2.;
                assert!(off.abs() <= 1.5, "{name} {hour}:{minute} {full}: {off}");
                let [from, to] = ink(&mut rt, [84. * u, 146. * u]);
                let off = (from + to) / 2. - w / 2.;
                assert!(off.abs() <= 2., "{name} date: {off}");
                if hour == 1 {
                    let before = hour_left.replace((full, left));
                    assert!(before.is_none_or(|(was, at)| was != full || at == left));
                }
            }
        }
        crate::clock::FIXED.set(None);
    }
}
