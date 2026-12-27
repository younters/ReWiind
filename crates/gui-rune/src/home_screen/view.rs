//! How the HOME screen looks: the bars, tiles, slot cards, quick controls and player cards.
//! Everything is placed in design units around the middle of the room between the bars, in one
//! arrangement for wide windows and one for tall ones.

use super::{Action, HomeScreen, Page, Quick, SLOTS, Shell, act, keeps_place, panel_action, step};
use crate::frame::{self, Act, Frame, Knob, TILE_RADIUS, dim, ink, knob, muted, place, status};
use crate::glyph::{self, Glyph};
use crate::panels;
use crate::settings;
use crate::tokens::{self as ui, label, motion};
use rune::{Color as C, El, SurfaceFit, col, el, row};
use std::rc::Rc;

fn pill<S: Shell>(s: &S, f: Frame, rect: [f32; 4], name: &str, action: Action) -> El {
    frame::pill(s, rect, f.u, &action.key(), name, move |s, _| {
        act(s, action)
    })
}

/// A tile's icon, name, and the line under it.
type Face<'a> = (Glyph, &'a str, &'a str);

fn tile<S: Shell>(
    s: &S,
    f: Frame,
    rect: [f32; 4],
    (icon, name, line): Face<'_>,
    size: [f32; 2],
    action: Action,
) -> El {
    let key = action.key();
    frame::tile(s, rect, f.u, icon, size, (&key, name, line), move |s, _| {
        act(s, action)
    })
}

pub(crate) fn view<S: Shell>(s: &S, w: f32, h: f32) -> El {
    // Keep the layer mounted on native so each bar can finish its own exit.
    let layer = motion::respect_preference(el().key("home-layer").size(w, h).absolute(0., 0.));
    let Some(home) = s.home() else { return layer };
    if let Some(panel) = &home.panel {
        return panel.view(w, h, s.status(), |s: &mut S, action, _| {
            panel_action(s, action)
        });
    }
    if s.settings().is_some() {
        let layer = layer.child(dim(w, h)).children(s.title_band(w));
        return settings_view(s, layer, w, h);
    }
    let players = s.players();
    let players = players.as_deref();
    let f = Frame::new(w, h, players);
    s.focus().begin();
    let page = el()
        .key(format!("home-actions-{:?}", home.page))
        .size(w, h)
        .absolute(0., 0.);
    // The page's own controls come first, so the focus starts there and not on Close.
    let page = motion::buttons(match home.page {
        Page::Main => main_page(s, home, f, page),
        Page::Save => save_page(s, home, f, page),
        Page::Controller => controller_page(s, home, f, page),
    });
    let title = match home.page {
        Page::Main if !s.game().is_empty() => s.game(),
        Page::Main => "HOME Menu",
        Page::Controller => "Controllers",
        Page::Save => "Save and load",
    };
    let under = match home.page {
        _ if home.sync_until.is_some() => "Game runs for 20s",
        Page::Main if s.game().is_empty() => "Paused",
        Page::Main => "HOME Menu",
        _ => s.game(),
    };
    // The other pages need the room for their titles.
    let main = home.page == Page::Main;
    let aside = if main { s.title_menu_width() } else { 0. };
    let bars = frame::bars(
        s,
        f,
        (title, under, aside),
        players,
        |s: &mut S, page, n| {
            act(s, Action::Player(page, n));
        },
    );
    let mut overlay = layer
        .child(dim(w, h))
        .children(s.title_band(w))
        .child(page)
        .children(bars)
        .children(main.then(|| s.title_menu(w, h, f.aside())).flatten());
    if home.sync_until.is_some() && home.asking.is_none() {
        overlay = overlay.child(status("Press the red SYNC button on the remote.", f));
    } else if !s.status().is_empty() && home.asking.is_none() {
        overlay = overlay.child(status(s.status(), f));
    }
    if let Some(asked) = home.asking {
        overlay = overlay.child(question(s, asked, f));
    }
    if let Some(ring) = s.focus().ring(f.u) {
        overlay = overlay.child(
            el().key("home-focus")
                .absolute(0., 0.)
                .size(w, h)
                .child(ring),
        );
    }
    finish(overlay)
}

/// Asks before doing what can't be undone. No stands first and has the focus.
fn question<S: Shell>(s: &S, asked: Action, f: Frame) -> El {
    let (icon, title, line, yes) = match asked {
        Action::Reset => (
            Glyph::Reset,
            "Reset the game?".to_owned(),
            "It starts again from the beginning. What you haven't saved is lost.".to_owned(),
            "Reset",
        ),
        Action::Fresh => (
            Glyph::Reset,
            "Start fresh?".to_owned(),
            "The game restarts and forgets where you left off. Your slots and the game's own \
             saves stay."
                .to_owned(),
            "Start fresh",
        ),
        Action::Save(slot) => {
            let when = s.slots().get(usize::from(slot - 1)).copied().flatten();
            let when = when.map_or_else(String::new, |ms| crate::clock::stamp(ms / 1000));
            (
                Glyph::Save,
                format!("Replace slot {slot}?"),
                format!(
                    "It holds your place from {when}. Saving here puts this moment there instead."
                ),
                "Replace",
            )
        }
        _ => (
            Glyph::Channels,
            "Go back to the Wii Menu?".to_owned(),
            "Your place in this game isn't kept. What you haven't saved is lost.".to_owned(),
            "Wii Menu",
        ),
    };
    let answer = |name, action: Action| -> frame::Answer<'_, S> {
        (
            action.key(),
            name,
            Box::new(move |s: &mut S, _| act(s, action)),
        )
    };
    frame::question(
        s,
        [f.w, f.h],
        f.u,
        (icon, &title, &line),
        [
            answer("Cancel", Action::Cancel),
            answer(yes, Action::Confirm),
        ],
    )
}

fn main_page<S: Shell>(s: &S, home: &HomeScreen, f: Frame, mut root: El) -> El {
    let quick = quick_controls(home);
    let tray = tray_height(f, quick.len());
    let (big, small, gap) = if f.tall {
        (232., 168., 18.)
    } else {
        (190., 100., 18.)
    };
    let height = big + gap + small + if quick.is_empty() { 0. } else { 26. + tray };
    let (f, mut y) = f.fit(height);
    let u = f.u;
    let half = (f.width - gap) / 2.;
    let leaving = if keeps_place(s) {
        "Your place is kept"
    } else {
        "Leave the game"
    };
    let out = if s.main_screen() {
        (Glyph::Fin, "Alchemii", "Back to your games", Action::Menu)
    } else {
        (Glyph::Channels, "Wii Menu", leaving, Action::Menu)
    };
    for (n, (icon, name, line, action)) in [
        out,
        (Glyph::Reset, "Reset", "Restart the game", Action::Reset),
    ]
    .into_iter()
    .enumerate()
    {
        let rect = f.rect(n as f32 * (half + gap), y, half, big);
        root = root.child(tile(s, f, rect, (icon, name, line), [84., 32.], action));
    }
    y += (big + gap) * u;
    let size = if f.tall { [64., 19.] } else { [58., ui::BODY] };
    let mut tiles = vec![
        // USB sessions cannot restore a saved radio connection.
        if s.usb_sync_available() {
            (Glyph::Remote, "SYNC", Action::Sync)
        } else {
            (Glyph::Save, "Save and load", Action::Page(Page::Save))
        },
        (Glyph::Pad, "Controllers", Action::Page(Page::Controller)),
        (
            Glyph::Sliders,
            "Settings",
            Action::Settings("home-page-settings", settings::Page::List),
        ),
    ];
    if s.main_screen() {
        tiles.insert(0, (Glyph::Disc, "Disc", Action::Open(panels::Kind::Disc)));
    }
    let recording = s.recording();
    if recording {
        tiles.push((Glyph::Record, "Stop recording", Action::StopRecording));
    }
    let size = if tiles.len() > 3 {
        // Four in the row leave less room for the names.
        [size[0] * 0.6, size[1] * 0.75]
    } else {
        size
    };
    let count = tiles.len() as f32;
    let each = (f.width - (count - 1.) * gap) / count;
    for (n, (icon, name, action)) in tiles.into_iter().enumerate() {
        let rect = f.rect(n as f32 * (each + gap), y, each, small);
        root = root.child(tile(s, f, rect, (icon, name, ""), size, action));
    }
    y += (small + 26.) * u;
    if quick.is_empty() {
        return root;
    }
    let [x, y, w, h] = f.rect(0., y, f.width, tray);
    root = root.child(place(ui::tray(el().key("tray"), u), [x, y, w, h]).radius(TILE_RADIUS * u));
    let n = quick.len() as f32;
    let field_h = quick_h(f.tall);
    for (i, control) in quick.into_iter().enumerate() {
        let i = i as f32;
        // The caption beside the control in a tall window, over it in a wide one.
        let (caption, field) = if f.tall {
            let y = y + (14. + i * (field_h + 12.)) * u;
            (
                [x + 20. * u, y, 176. * u, field_h * u],
                [x + 200. * u, y, w - 220. * u, field_h * u],
            )
        } else {
            let cell = w / n;
            let x = x + i * cell + 16. * u;
            let w = cell - 32. * u;
            (
                [x, y + 10. * u, w, 26. * u],
                [x, y + 42. * u, w, field_h * u],
            )
        };
        root = quick_view(s, f, root, &control, caption, field);
    }
    root
}

/// A quick control's height: enough for a finger in a tall window.
const fn quick_h(tall: bool) -> f32 {
    if tall { 60. } else { 44. }
}

fn tray_height(f: Frame, controls: usize) -> f32 {
    if f.tall {
        controls as f32 * (quick_h(true) + 12.) + 16.
    } else {
        100.
    }
}

struct Control {
    quick: Quick,
    key: &'static str,
    icon: Glyph,
    caption: &'static str,
    value: String,
    /// How full the control's track is, for a level.
    level: Option<f32>,
    locked: bool,
}

fn quick_controls(home: &HomeScreen) -> Vec<Control> {
    let Some(settings) = &home.quick else {
        return Vec::new();
    };
    let mut list = Vec::new();
    if let Some((sound, locked)) = settings.quick_volume() {
        list.push(Control {
            quick: Quick::Volume,
            key: "quick-volume",
            icon: if sound.mute {
                Glyph::Muted
            } else {
                Glyph::Speaker
            },
            caption: "Volume",
            value: if sound.mute {
                "Muted".into()
            } else {
                format!("{:.0} %", sound.volume * 100.)
            },
            level: Some(if sound.mute { 0. } else { sound.volume }),
            locked,
        });
    }
    for (key, setting, icon, caption) in [
        ("quick-size", "display_fit", Glyph::Frame, "Picture size"),
        ("quick-scale", "scale", Glyph::Pixels, "Resolution"),
    ] {
        if let Some(shown) = settings.quick_row(setting) {
            list.push(Control {
                quick: Quick::Display(setting),
                key,
                icon,
                caption,
                value: match shown.selected_label.split_once(" (") {
                    // "2× (1280×960)" in less room.
                    Some((scale, size)) if setting == "scale" => format!(
                        "{} · {}",
                        scale.replace("Original", "1×"),
                        size.trim_end_matches(')')
                    ),
                    _ => shown.selected_label,
                },
                level: None,
                locked: shown.locked,
            });
        }
    }
    list
}

/// A setting to step right on the page: a sunk value between two round buttons.
fn quick_view<S: Shell>(
    s: &S,
    f: Frame,
    root: El,
    control_: &Control,
    [cx, cy, cw, ch]: [f32; 4],
    [x, y, w, h]: [f32; 4],
) -> El {
    let u = f.u;
    let colors = ui::palette();
    let &Control {
        quick,
        key,
        level,
        locked,
        ..
    } = control_;
    let mut caption = row()
        .absolute(cx, cy)
        .size(cw, ch)
        .items_center()
        .gap(9. * u)
        .child(glyph::view(
            control_.icon,
            20. * u,
            C::srgb(colors.accent),
            C::srgb(colors.paper),
        ))
        .child(ink(control_.caption, ui::CAPTION + 2., u));
    if !f.tall {
        caption = caption.justify_center();
    }
    let k = Knob {
        key,
        name: control_.caption,
        value: &control_.value,
        size: ui::CAPTION + 2.,
        level,
        locked,
        help: locked.then_some("Chosen when Alchemii was started."),
        ..Knob::default()
    };
    let act = Act::Step(Rc::new(move |s: &mut S, up| step(s, quick, up)));
    root.child(caption)
        .children(knob(s, u, &k, [x, y, w, h], act))
}

fn save_page<S: Shell>(s: &S, home: &HomeScreen, f: Frame, mut root: El) -> El {
    let states = s.save_states();
    let slots = s.slots();
    let gap = 18.;
    let (cw, ch) = if f.tall {
        (f.width, 184.)
    } else {
        ((f.width - 2. * gap) / 3., 336.)
    };
    // Back, and Start fresh with a line on what it does.
    let button = if f.tall { [520., 72.] } else { [441., 66.] };
    let lines = if f.tall && states { 2. } else { 1. };
    let rows = if f.tall { SLOTS as f32 } else { 1. };
    let note = if states { 0. } else { 34. };
    let height = rows * (ch + gap) + 8. + note + lines * (button[1] + 12.) - 12.;
    // A tall page leaves the line that says "Saved" its place under the last button.
    let clear = if f.tall { 46. } else { 0. };
    let (f, mut y) = f.clear(0., clear).fit(height);
    let u = f.u;
    for n in 0..SLOTS {
        let i = f32::from(n);
        let (x, dy) = if f.tall {
            (0., i * (ch + gap))
        } else {
            (i * (cw + gap), 0.)
        };
        let rect = f.rect(x, y + dy * u, cw, ch);
        let saved = slots.get(usize::from(n)).copied().flatten();
        root = slot_card(s, home, f, root, n + 1, saved, rect);
    }
    y += (rows * (ch + gap) + 8.) * u;
    if !states {
        root = root.child(
            el().size(f.w, 26. * u)
                .absolute(0., y)
                .center()
                .key("home-save-note")
                .child(
                    label(
                        "Save states are not available in this game yet.",
                        ui::NOTE * u,
                    )
                    .color(C::WHITE)
                    .max_w(f.w - 32. * u)
                    .truncate(),
                ),
        );
        y += note * u;
    }
    let across = |n: f32| {
        if f.tall {
            f.rect(0., y + n * (button[1] + 12.) * u, button[0], button[1])
        } else {
            f.rect(n * (button[0] + gap), y, button[0], button[1])
        }
    };
    if !states {
        let rect = f.rect((f.width - 288.) / 2., y, 288., 62.);
        return root.child(pill(s, f, rect, "Back", Action::Page(Page::Main)));
    }
    let (back, fresh) = if f.tall {
        (across(1.), across(0.))
    } else {
        (across(0.), across(1.))
    };
    let radius = fresh[3] / 2.;
    let face = ui::raised(col(), ui::palette().face, u)
        .radius(radius)
        .border(ui::RIM * u, ui::rim())
        .center()
        .child(ink("Start fresh", 22., u))
        .child(muted("Restart and forget where you left off", 16., u));
    root.child(pill(s, f, back, "Back", Action::Page(Page::Main)))
        .child(frame::press(
            s,
            face,
            fresh,
            radius,
            u,
            (&Action::Fresh.key(), "Start fresh"),
            |s, _| act(s, Action::Fresh),
        ))
}

/// One save slot: the picture of its moment, when that was, and its two buttons.
fn slot_card<S: Shell>(
    s: &S,
    home: &HomeScreen,
    f: Frame,
    root: El,
    slot: u8,
    saved: Option<u64>,
    rect: [f32; 4],
) -> El {
    let u = f.u;
    let colors = ui::palette();
    let [x, y, w, h] = rect;
    let pad = 14. * u;
    // Beside the text in a tall window, over it in a wide one.
    let picture = if f.tall {
        [x + pad, y + pad, 214. * u, h - 2. * pad]
    } else {
        [x + pad, y + pad, w - 2. * pad, 178. * u]
    };
    let (tx, ty) = if f.tall {
        (picture[0] + picture[2] + 18. * u, y + 18. * u)
    } else {
        (x + pad + 4. * u, picture[1] + picture[3] + 10. * u)
    };
    let room = x + w - pad - tx;
    let radius = 18. * u;
    let image = home
        .pictures
        .get(usize::from(slot - 1))
        .and_then(Option::as_ref)
        .filter(|_| saved.is_some());
    let mut hollow = ui::sunk(place(el(), picture), colors.field, u)
        .radius(radius)
        .key(format!("home-picture-{slot}"));
    hollow = match image {
        Some(pixels) => hollow
            .fill(C::srgb(0))
            .clip_rounded(radius)
            // Whole, whatever its shape, over black like the screen it was on.
            .child(
                el().absolute(0., 0.)
                    .size(picture[2], picture[3])
                    .pixels_fit(pixels, SurfaceFit::Fit),
            )
            .child(ui::gloss(picture[2], picture[3], radius, u)),
        None => hollow
            .border(2. * u, C::srgb(colors.frame).alpha(0.6))
            .center()
            .child(glyph::view(
                if saved.is_some() {
                    Glyph::Picture
                } else {
                    Glyph::Plus
                },
                54. * u,
                C::srgb(colors.frame),
                C::srgb(colors.field),
            )),
    };
    let when = match saved {
        Some(ms) => crate::clock::stamp(ms / 1000),
        None => "Empty".to_owned(),
    };
    let bh = if f.tall { 60. } else { 50. } * u;
    let (bw, gap) = ((room - 10. * u) / 2., 10. * u);
    let by = y + h - pad - bh;
    let save = [tx, by, bw, bh];
    let load = [tx + bw + gap, by, bw, bh];
    let (save, load) = if f.tall {
        (save, load)
    } else {
        // Line the pair up with the picture's edges.
        let bw = (picture[2] - gap) / 2.;
        (
            [picture[0], by, bw, bh],
            [picture[0] + bw + gap, by, bw, bh],
        )
    };
    let root = root
        .child(
            ui::raised(place(el(), rect), colors.face, u)
                .key(format!("home-slot-{slot}"))
                .radius(TILE_RADIUS * u)
                .border(ui::RIM * u, ui::rim()),
        )
        .child(hollow)
        .child(
            ink(format!("Slot {slot}"), ui::BODY, u)
                .max_w(room)
                .truncate()
                .absolute(tx, ty),
        )
        .child(
            muted(when, 19., u)
                .key(format!("home-when-{slot}"))
                .max_w(room)
                .truncate()
                .absolute(tx, ty + 32. * u),
        )
        .child(pill(s, f, save, "Save", Action::Save(slot)));
    if saved.is_some() {
        root.child(pill(s, f, load, "Load", Action::Load(slot)))
    } else {
        // Nothing to load: the button's place stays, without its shine.
        root.child(frame::hollow(load, "Load", u))
    }
}

/// The controller pages and tools this window has, over Back.
fn controller_page<S: Shell>(s: &S, home: &HomeScreen, f: Frame, mut root: El) -> El {
    let list = super::controller_actions(home);
    let is_page = |action| matches!(action, Action::Settings(..) | Action::Open(_));
    // The pages stand apart from what acts on the pointer, where a row holds them all.
    // One tool alone would be as wide as the page, so it joins them.
    let split = list.partition_point(|&(_, _, action)| is_page(action));
    let split = if f.tall || list.len() - split == 1 {
        list.len()
    } else {
        split
    };
    let (pages, pointer) = list.split_at(split);
    let columns = match pages.len() {
        _ if f.tall => 2,
        5 | 6 => 3,
        _ => 4,
    };
    let rows: Vec<_> = pages
        .chunks(columns)
        .chain(pointer.chunks(columns))
        .collect();
    let (gap, back) = (14., 62.);
    // Many rows close up to stay between the bars.
    let room = f.h / f.u - f.top - f.bottom - 40. - back;
    let height = (room / rows.len().max(1) as f32 - gap).min(150.);
    let size = [(height * 0.5).min(74.), if f.tall { 20. } else { 23. }];
    let mut y = f.start((height + gap) * rows.len() as f32 + back);
    for row in rows {
        let n = row.len() as f32;
        let width = (f.width - gap * (n - 1.)) / n;
        for (i, &(icon, name, action)) in row.iter().enumerate() {
            let rect = f.rect(i as f32 * (width + gap), y, width, height);
            root = root.child(tile(s, f, rect, (icon, name, ""), size, action));
        }
        y += (height + gap) * f.u;
    }
    let rect = f.rect((f.width - 288.) / 2., y, 288., back);
    root.child(pill(s, f, rect, "Back", Action::Page(Page::Main)))
}

/// The home menu's settings pages in HOME's own frame, with their focus ring.
fn settings_view<S: Shell>(s: &S, layer: El, w: f32, h: f32) -> El {
    s.focus().begin();
    let u = Frame::new(w, h, s.players().as_deref()).u;
    let parts = settings::view(s, w, h);
    let mut layer = layer.children(parts);
    if s.settings()
        .is_some_and(|settings| settings.page != settings::Page::Sounds)
    {
        layer = crate::wheel::turns(layer, |s: &mut S, forward, _| {
            if let Some(settings) = s.settings_mut() {
                settings.turn_page(forward);
            }
        });
    }
    if let Some(ring) = s.focus().ring(u) {
        layer = layer.child(
            el().key("home-settings-focus")
                .absolute(0., 0.)
                .size(w, h)
                .child(ring),
        );
    }
    finish(layer)
}

fn finish(overlay: El) -> El {
    // The web canvas removes the whole layer on close.
    #[cfg(target_arch = "wasm32")]
    let overlay = motion::canvas(overlay);
    overlay
}
