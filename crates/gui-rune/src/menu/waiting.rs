//! The page a title is waited for on: the player started it from the Wii Menu or from another
//! title, and it is being built first (spec 03h section 5.5). It starts by itself.

use super::{GettingReady, Press, Screen, State};
use crate::cue::{self, Cue};
use crate::focus::target;
use crate::frame;
use crate::theme;
use crate::tokens::{self as ui, label, motion};
use rune::{Color as C, El, el};

/// Shows the page while the player waits. True when something shows differently.
pub(super) fn follow(s: &mut State) -> bool {
    let now = s.menu.getting_ready();
    if now == s.waiting {
        return false;
    }
    if now.is_none() {
        s.screen = Screen::Home;
    } else if s.waiting.is_none() {
        if s.settings.take().is_some() {
            s.menu.dsu_stop();
        }
        s.setting_up = false;
        s.title_open = false;
        s.screen = Screen::Waiting;
        s.focus.put(None);
    }
    s.waiting = now;
    true
}

/// Back to the main screen, which the title was started from.
pub(super) fn stop(s: &mut State) {
    cue::play(Cue::Back);
    if let Err(error) = s.menu.stop_waiting() {
        s.fail(error);
    }
}

pub(super) fn view(waiting: &GettingReady, s: &State, mut root: El, sheet: &ui::Sheet) -> El {
    const BAR: f32 = 10.;
    let ui::Sheet { w, u, .. } = *sheet;
    let colors = if theme::dark() {
        ui::palette()
    } else {
        ui::channel_palette()
    };
    let title = format!("Getting {} ready…", waiting.name);
    let title = frame::lines(&title, ui::DATE, sheet.width(1000.));
    let title_h = title.len() as f32 * ui::DATE * 1.35;
    let stage_h = ui::BODY * 1.35;
    let top = sheet.top(title_h + 34. + stage_h + 20. + BAR + 24. + stage_h);
    let stage = top + (title_h + 34.) * u;
    let bar = stage + (stage_h + 20.) * u;
    let width = sheet.width(460.) * u;
    let text = if waiting.stage.is_empty() {
        "Building…"
    } else {
        &waiting.stage
    };
    root = root
        .child(frame::centered(&title, ui::DATE, w, top, u))
        .child(
            el().key("stage")
                .size(w, stage_h * u)
                .absolute(0., stage)
                .center()
                .gap(12. * u)
                .child(motion::spinner(ui::dots(u).key("spinner")))
                .child(label(text, ui::BODY * u).color(C::srgb(colors.muted))),
        )
        .child(frame::centered(
            &["It starts when it is ready.".to_owned()],
            ui::NOTE,
            w,
            bar + (BAR + 24.) * u,
            u,
        ));
    // Only where the stage knows how far it is.
    if let Some(progress) = waiting.progress {
        root = root.child(
            el().key("track")
                .size(width, BAR * u)
                .absolute((w - width) / 2., bar)
                .radius(BAR / 2. * u)
                .fill(C::srgb(colors.frame))
                .child(
                    el().key("progress")
                        .h(BAR * u)
                        .animated_width(width * progress.clamp(0., 1.), motion::adjust())
                        .radius(BAR / 2. * u)
                        .fill(C::srgb(colors.accent)),
                ),
        );
    }
    let rect @ [x, y, width, height] = sheet.button(0);
    let face = ui::pill("Wii Menu", width / u, height / u, ui::ACTION, u).absolute(x, y);
    let back: Press = |s, _| stop(s);
    root.child(target(s, face, "waiting-back", rect, "Wii Menu", back))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::menu::GameWindow;
    use crate::settings::Offered;
    use crate::settings::tests::{Files, metal_like, open_with};
    use rune::{Key, KeyEvent, Runtime};
    use std::sync::Mutex;

    fn set(files: &Mutex<Files>, rt: &mut Runtime<State>, to: Option<GettingReady>) {
        files.lock().unwrap().getting_ready = to;
        for _ in 0..20 {
            rt.frame(1. / 60.);
        }
    }

    fn building(progress: f32) -> Option<GettingReady> {
        Some(GettingReady {
            name: "Kite Club".into(),
            stage: format!("Compiling {:.0}%", progress * 100.),
            progress: Some(progress),
        })
    }

    #[test]
    fn a_title_that_is_built_first_is_waited_for_on_its_own_page() {
        let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 40);
        // Whatever was open: the player looks at the title they started.
        set(&files, &mut rt, building(0.25));
        let shows = |rt: &Runtime<State>, text: &str| {
            let all = rt.elements();
            all.iter()
                .any(|e| !e.exiting && e.text.as_deref() == Some(text))
        };
        assert!(shows(&rt, "Getting Kite Club ready…") && shows(&rt, "Compiling 25%"));
        assert!(rt.find("options").is_none() && rt.find("waiting-back").is_some());
        set(&files, &mut rt, building(0.5));
        assert!(shows(&rt, "Compiling 50%"));

        // Done: it starts, and no tiles show before the cover is there.
        {
            let mut files = files.lock().unwrap();
            files.getting_ready = None;
            files.running = true;
            files.game_window = GameWindow::Booting;
        }
        rt.frame(1.);
        assert!(rt.state.handoff.busy() && rt.state.waiting.is_none());
    }

    #[test]
    fn back_stops_the_waiting() {
        for by_key in [true, false] {
            let (files, mut rt) = open_with(metal_like(), Offered::DESKTOP, 40);
            set(&files, &mut rt, building(0.25));
            if by_key {
                rt.key(KeyEvent {
                    key: Key::Escape,
                    mods: Default::default(),
                });
            } else {
                rt.click("waiting-back");
            }
            for _ in 0..20 {
                rt.frame(1. / 60.);
            }
            assert!(files.lock().unwrap().getting_ready.is_none());
            assert!(rt.state.screen == Screen::Home);
        }
    }
}
