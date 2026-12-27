//! The Menu sounds page: volumes, a style for everything, and a style for each sound. Every
//! change is heard, applied and saved at once. The list scrolls; keys and pads bring the
//! focused control into view.

use crate::cue::{self, Cue};
use crate::focus::target;
use crate::frame::{self, Act, Frame, Knob};
use crate::settings::Host;
use crate::sound;
use crate::tokens::{self as ui, label};
use alchemii_ui_sound::{Slot, Style};
use rune::{Color as C, El, ScrollPos, ScrollSpec, Tx, el};
use std::rc::Rc;

/// The scrolling list, and the prefix of every key in it.
pub(crate) const LIST: &str = "sounds-list";
pub(crate) const PREFIX: &str = "sound-";

const HEADING: f32 = 44.;
/// The option columns' share of a wide row, and the gaps between them.
const CELLS: f32 = 430.;
const CELL_GAP: f32 = 12.;
const INSET: f32 = 20.;

#[derive(Clone, Copy)]
enum Item {
    Heading(&'static str),
    /// The music's volume, or the effects'.
    Volume(bool),
    /// One style for everything (`None`), or a sound's own.
    Choice(Option<Slot>),
}

const ITEMS: [Item; 26] = [
    Item::Heading("Volume"),
    Item::Volume(true),
    Item::Volume(false),
    Item::Heading("Style"),
    Item::Choice(None),
    Item::Heading("Music"),
    Item::Choice(Some(Slot::MenuMusic)),
    Item::Choice(Some(Slot::SettingsMusic)),
    Item::Heading("Buttons"),
    Item::Choice(Some(Slot::Hover)),
    Item::Choice(Some(Slot::Select)),
    Item::Choice(Some(Slot::Back)),
    Item::Choice(Some(Slot::Toggle)),
    Item::Choice(Some(Slot::Tick)),
    Item::Heading("Pages and games"),
    Item::Choice(Some(Slot::Page)),
    Item::Choice(Some(Slot::Edge)),
    Item::Choice(Some(Slot::Preview)),
    Item::Choice(Some(Slot::Start)),
    Item::Choice(Some(Slot::Return)),
    Item::Heading("HOME Menu and messages"),
    Item::Choice(Some(Slot::Home)),
    Item::Choice(Some(Slot::Dialog)),
    Item::Choice(Some(Slot::Error)),
    Item::Choice(Some(Slot::BuildDone)),
    Item::Choice(Some(Slot::Pad)),
];

/// A row's height: in a tall window the name stands over the options.
fn height(item: Item, tall: bool) -> f32 {
    match item {
        Item::Heading(_) => HEADING,
        _ if tall => 100.,
        _ => 58.,
    }
}

/// The key of an option's button.
pub(crate) fn key(slot: Option<Slot>, style: Style) -> String {
    let row = slot.map_or("style", Slot::id);
    format!("{PREFIX}{row}-{}", style as usize + 1)
}

fn answer<H: Host>(s: &mut H, saved: Result<(), String>) {
    if let Some(settings) = s.settings_mut() {
        settings.error = saved.err();
        if settings.error.is_some() {
            cue::play(Cue::Error);
        }
    }
}

/// An option, `[w, h]` in points: standing up in the accent's colour while it is in use.
fn cell(name: &str, chosen: bool, [w, h]: [f32; 2], u: f32) -> El {
    let p = ui::palette();
    let face = el().size(w, h).radius(h / 2.);
    let face = if chosen {
        ui::chosen(face, h, u)
    } else {
        ui::raised(face, p.face, u).border(ui::RIM * u, ui::rim())
    };
    let words = if chosen {
        ui::chosen_label(name, 20. * u)
    } else {
        label(name, 20. * u).color(C::srgb(p.ink))
    };
    let face = face.center().child(words.max_w(w - 16. * u).truncate());
    ui::motion::glow(face, [w, h], h / 2., u)
}

/// The list at `top` in points, `shown` units of it at a time.
pub(crate) fn view<H: Host>(s: &H, f: Frame, top: f32, shown: f32) -> El {
    let u = f.u;
    let scrolled = s.settings().map_or(0., |settings| settings.scrolled);
    let left = f.left;
    s.focus().limit(PREFIX, [top, top + shown * u]);
    let levels = sound::levels();
    let cells = if f.tall { f.width - 2. * INSET } else { CELLS };
    // Where a row's controls start, and how tall they are.
    let (cell_x, down, cell_h) = if f.tall {
        (INSET, 32., 56.)
    } else {
        (f.width - INSET - CELLS, 0., 48.)
    };
    let mut content = el()
        .w_full()
        .h(ITEMS.iter().map(|&item| height(item, f.tall)).sum::<f32>() * u);
    let mut y = 0.;
    for item in ITEMS {
        let caption = |name: &str| {
            let h = if f.tall { 28. } else { cell_h };
            el().absolute((INSET + 6.) * u, y * u)
                .size((f.width - 2. * INSET) * u, h * u)
                .items_center()
                .child(frame::ink(name, ui::NOTE, u))
        };
        match item {
            Item::Heading(name) => {
                content = content.child(
                    label(name, 18. * u)
                        .color(C::srgb(ui::palette().muted))
                        .absolute((INSET + 6.) * u, (y + 14.) * u),
                );
            }
            Item::Volume(music) => {
                let (name, id, volume) = if music {
                    ("Music", "music", levels.music)
                } else {
                    ("Effects", "effects", levels.effects)
                };
                let value = if volume == 0 {
                    "Off".to_owned()
                } else {
                    format!("{volume} %")
                };
                let key = format!("{PREFIX}{id}-volume");
                let named = format!("{name} volume");
                let k = Knob {
                    key: &key,
                    name: &named,
                    value: &value,
                    size: 20.,
                    level: Some(f32::from(volume) / 100.),
                    ..Knob::default()
                };
                // The knob draws in the list and is focused in the window.
                let at = [cell_x * u, (y + down) * u, cells * u, cell_h * u];
                let step = Rc::new(move |s: &mut H, up| answer(s, sound::step(music, up)));
                let shift = [left, top - scrolled];
                content = content.child(caption(name)).children(frame::knob_in(
                    s,
                    u,
                    &k,
                    at,
                    shift,
                    Act::Step(step),
                ));
            }
            Item::Choice(slot) => {
                let name = slot.map_or("Everything", Slot::name);
                content = content.child(caption(name));
                let current = match slot {
                    Some(slot) => Some(levels.choices.get(slot)),
                    None => levels.choices.uniform(),
                };
                let n = Style::ALL.len() as f32;
                let width = (cells - (n - 1.) * CELL_GAP) / n;
                for (n, style) in Style::ALL.into_iter().enumerate() {
                    let x = (cell_x + n as f32 * (width + CELL_GAP)) * u;
                    let at = (y + down) * u;
                    let size = [width * u, cell_h * u];
                    let chosen = current == Some(style);
                    content = content.child(target(
                        s,
                        cell(style.name(), chosen, size, u).absolute(x, at),
                        key(slot, style),
                        [left + x, top + at - scrolled, size[0], size[1]],
                        &format!(
                            "{name}: {} {}{}",
                            n + 1,
                            style.name(),
                            if chosen { ", in use" } else { "" }
                        ),
                        move |s: &mut H, _: &mut Tx| answer(s, sound::choose(slot, style)),
                    ));
                }
            }
        }
        y += height(item, f.tall);
    }
    el().key(LIST)
        .size(f.width * u, shown * u)
        .absolute(left, top)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(14. * u)
        .on_scroll_offset_state(
            |s: &mut H, at: ScrollPos, tx: &mut Tx| match s.settings_mut() {
                Some(settings) if settings.scrolled != at.offset[1] => {
                    settings.scrolled = at.offset[1];
                }
                _ => tx.live_only(),
            },
        )
        .child(content)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
