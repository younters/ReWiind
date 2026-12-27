//! Every screen and state of the shell, visited in turn: once to check that each fits every
//! window shape, and on request to draw it (`ALCHEMII_DESIGN`, see `design.rs`). The visits
//! themselves are beside the windows they open: the home menu's in `settings.rs`, the game
//! window's in `game.rs`, the browser's in `page.rs`. A new screen belongs in one of them.

use crate::design::SHAPES;
use crate::theme::{self, Accent, Appearance};
use rune::Runtime;

/// What is done with each screen, once it shows.
pub(crate) trait Visit {
    fn see<S: 'static>(&mut self, rt: &mut Runtime<S>, screen: &str);
}

pub(crate) fn tour(visit: &mut impl Visit) {
    crate::clock::FIXED.set(Some(1_797_724_800 + 3_600 * 19 + 60 * 42));
    crate::settings::tests::tour(visit);
    crate::menu::save_data::tests::tour(visit);
    crate::game::tests::tour(visit);
    crate::page::tests::tour(visit);
    crate::clock::FIXED.set(None);
}

/// A made-up game's picture, `w`×`h` in RGBA.
pub(crate) fn picture(n: usize, w: usize, h: usize) -> Vec<u8> {
    const SKY: [[f32; 3]; 6] = [
        [80., 160., 230.],
        [240., 150., 80.],
        [60., 50., 110.],
        [120., 200., 150.],
        [230., 110., 140.],
        [40., 90., 120.],
    ];
    let sky = SKY[n % SKY.len()];
    let mut bytes = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (x as f32 / h as f32, y as f32 / h as f32);
            let sun = ((u - 0.5 - (n % 4) as f32 * 0.3).powi(2) + (v - 0.35).powi(2)).sqrt();
            let hill = 0.68 + 0.1 * (u * (2. + (n % 3) as f32) + n as f32).sin();
            let lit = if sun < 0.17 {
                1.5
            } else if v > hill {
                0.45
            } else {
                0.8 + v * 0.4
            };
            bytes.extend(sky.map(|c| (c * lit).min(255.) as u8));
            bytes.push(255);
        }
    }
    bytes
}

/// Draws each screen into `<dir>/<screen>@<shape>@<look>.png`. `ALCHEMII_SHAPE`,
/// `ALCHEMII_LOOK` and `ALCHEMII_SCREEN` (a part of the name) narrow it down.
struct Shots(std::path::PathBuf);

impl Visit for Shots {
    fn see<S: 'static>(&mut self, rt: &mut Runtime<S>, screen: &str) {
        let wanted = |name: &str, value: &str| {
            std::env::var(name).is_ok_and(|list| list.split(',').any(|one| one == value))
        };
        if std::env::var("ALCHEMII_SCREEN").is_ok_and(|part| !screen.contains(&part)) {
            return;
        }
        for (shape, w, h) in SHAPES {
            if !wanted("ALCHEMII_SHAPE", shape) {
                continue;
            }
            rt.set_viewport((w, h), 1.);
            for (look, appearance, accent) in [
                ("light", Appearance::Light, Accent::Blue),
                ("dark", Appearance::Dark, Accent::Blue),
                ("orange", Appearance::Light, Accent::Orange),
                ("green", Appearance::Light, Accent::Green),
                ("silver", Appearance::Light, Accent::Silver),
                ("orange-dark", Appearance::Dark, Accent::Orange),
                ("green-dark", Appearance::Dark, Accent::Green),
                ("silver-dark", Appearance::Dark, Accent::Silver),
            ] {
                if !wanted("ALCHEMII_LOOK", look) {
                    continue;
                }
                theme::choose(appearance, accent).unwrap();
                rt.invalidate();
                rt.pointer_leave();
                crate::design::capture(rt, &self.0, &format!("{screen}@{shape}@{look}"));
            }
        }
        theme::choose(Appearance::Light, Accent::Blue).unwrap();
        rt.set_viewport((1280., 800.), 1.);
        crate::design::settle(rt);
    }
}

#[test]
#[ignore]
fn design_screens() {
    let Some(dir) = crate::design::dir() else {
        return;
    };
    tour(&mut Shots(dir));
}

/// Where two things may meet on purpose: a part of the screen's name, the start of the
/// element's key, and why.
const EXCEPTIONS: [(&str, &str, &str); 3] = [
    ("", "next-slice", "the next page runs off the window"),
    (
        "",
        "previous-slice",
        "the previous page runs off the window",
    ),
    ("", "balloon-", "a tile's name floats over what is above it"),
];

/// Texts that come from the player's files, so they may be cut to fit.
const OWN_WORDS: [&str; 2] = ["Everness", "/Volumes/Games"];

/// Layers that cover what is under them: only what is on the last one can be reached.
const LAYERS: [&str; 5] = [
    "home-ask",
    "launch-fade",
    "title-sheet",
    "tool-layer",
    "tools",
];

/// Lays each screen out at every window shape and notes what doesn't fit.
#[derive(Default)]
struct Fits(Vec<String>);

impl Visit for Fits {
    fn see<S: 'static>(&mut self, rt: &mut Runtime<S>, screen: &str) {
        for (shape, w, h) in SHAPES {
            rt.set_viewport((w, h), 1.);
            rt.pointer_leave();
            crate::design::settle(rt);
            let found = flaws(&rt.elements(), w, h, screen);
            for warning in rt.overflow_warnings() {
                if warning.kind != rune::OverflowKind::Escape {
                    self.0
                        .push(format!("{screen} at {shape}: {}", warning.message));
                }
            }
            let found = found
                .into_iter()
                .map(|f| format!("{screen} at {shape}: {f}"));
            self.0.extend(found);
        }
        rt.set_viewport((1280., 800.), 1.);
        crate::design::settle(rt);
    }
}

/// How far apart two rectangles `[x, y, w, h]` are; negative by how much they overlap.
fn apart(a: [f32; 4], b: [f32; 4]) -> f32 {
    let x = (b[0] - a[0] - a[2]).max(a[0] - b[0] - b[2]);
    let y = (b[1] - a[1] - a[3]).max(a[1] - b[1] - b[3]);
    x.max(y)
}

/// How far `a` keeps inside `b`; negative by how much it sticks out.
fn within(a: [f32; 4], b: [f32; 4]) -> f32 {
    (a[0] - b[0])
        .min(a[1] - b[1])
        .min(b[0] + b[2] - a[0] - a[2])
        .min(b[1] + b[3] - a[1] - a[3])
}

/// The uppermost of [`LAYERS`], when one shows.
pub(crate) fn layer(all: &[rune::ElementInfo]) -> Option<usize> {
    (0..all.len()).rev().find(|&i| {
        !all[i].exiting
            && all[i]
                .key
                .as_deref()
                .is_some_and(|key| LAYERS.contains(&key))
    })
}

fn flaws(all: &[rune::ElementInfo], w: f32, h: f32, screen: &str) -> Vec<String> {
    const NEAR: f32 = 0.6;
    let up = |from: usize| std::iter::successors(Some(from), |&i| all[i].parent);
    let key = |i: usize| all[i].key.as_deref().unwrap_or_default();
    let layer = layer(all);
    let seen: Vec<usize> = (0..all.len())
        .filter(|&i| {
            let e = &all[i];
            !e.exiting
                && e.opacity > 0.05
                && e.visible[2] > 1.
                && e.visible[3] > 1.
                && layer.is_none_or(|layer| up(i).skip(1).any(|i| i == layer))
                // The home menu's other pages, which show at its sides.
                && !up(i).any(|i| key(i).starts_with("grid-") && all[i].rect[0].abs() > 1.)
                && !up(i).any(|i| {
                    EXCEPTIONS
                        .iter()
                        .any(|(on, start, _)| screen.contains(on) && key(i).starts_with(start))
                })
        })
        .collect();
    let name = |i: usize| match &all[i].text {
        Some(text) => format!("“{text}”"),
        None => key(i).to_owned(),
    };
    let button = |i: usize| all[i].role == "button";
    let controls: Vec<usize> = seen.iter().copied().filter(|&i| button(i)).collect();
    let texts: Vec<usize> = seen
        .iter()
        .copied()
        .filter(|&i| all[i].text.as_deref().is_some_and(|t| !t.trim().is_empty()))
        .collect();
    let rules: Vec<usize> = seen.iter().copied().filter(|&i| key(i) == "rule").collect();
    let trays: Vec<usize> = seen
        .iter()
        .copied()
        .filter(|&i| key(i).starts_with("tray"))
        .collect();
    let mut found = Vec::new();
    // Every accent line is drawn `RULE` units thick, which tells how large a unit is here.
    let unit = rules.first().map_or((w / 1280.).min(h / 795.), |&i| {
        all[i].rect[3] / crate::tokens::RULE
    });
    let gap = crate::tokens::GAP * unit - NEAR;
    // A list scrolls its rows past its own edge.
    let whole = |i: usize| within(all[i].rect, all[i].visible) > -NEAR;

    if controls.is_empty() && !screen.starts_with("stats") {
        found.push("nothing to choose".into());
    }
    for (n, &a) in controls.iter().enumerate() {
        // The title bar's own controls stand as near the top as the window's buttons.
        if whole(a) && !key(a).starts_with("title-") && within(all[a].rect, [0., 0., w, h]) < gap {
            found.push(format!("{} is at the window's edge", name(a)));
        }
        for &b in &controls[n + 1..] {
            if apart(all[a].visible, all[b].visible) < -NEAR {
                found.push(format!("{} and {} overlap", name(a), name(b)));
            }
        }
        for &tray in &trays {
            let (rect, tray) = (all[a].rect, all[tray].rect);
            if whole(a) && apart(rect, tray) < gap && within(rect, tray) < gap {
                found.push(format!("{} is at its tray's edge", name(a)));
            }
        }
    }
    for &rule in &rules {
        for &i in controls.iter().chain(&texts) {
            if whole(i) && apart(all[i].rect, all[rule].rect) < gap {
                found.push(format!("{} is at an accent line", name(i)));
            }
        }
    }
    for (n, &a) in texts.iter().enumerate() {
        let e = &all[a];
        let text = e.text.as_deref().unwrap_or_default();
        if e.text_cut && !OWN_WORDS.iter().any(|own| text.contains(own)) {
            found.push(format!("{} is cut", name(a)));
        }
        if whole(a) && e.text_size.is_some_and(|[_, high]| high > e.rect[3] + 1.) {
            found.push(format!("{} is higher than its box", name(a)));
        }
        let on = up(a).find(|&i| button(i));
        let room = on.map_or([0., 0., w, h], |i| all[i].rect);
        if whole(a) && within(e.rect, room) < -NEAR {
            found.push(format!(
                "{} leaves {}",
                name(a),
                on.map_or("the window".into(), name)
            ));
        }
        for &b in &controls {
            if Some(b) != on && apart(e.visible, all[b].visible) < -NEAR {
                found.push(format!("{} and {} overlap", name(a), name(b)));
            }
        }
        for &b in &texts[n + 1..] {
            if apart(e.visible, all[b].visible) < -2. {
                found.push(format!("{} and {} overlap", name(a), name(b)));
            }
        }
    }
    found
}

/// Nothing touches, crosses, leaves or is cut, on any screen at any shape.
#[test]
fn every_screen_is_tidy_at_every_window_shape() {
    let mut fits = Fits::default();
    tour(&mut fits);
    let count = fits.0.len();
    assert!(count == 0, "{count} flaws:\n{}", fits.0.join("\n"));
}
