//! The frame every page over the game and every settings page stands in: a bar along the top
//! with the title, the game's name, the clock and Close, and one along the bottom with a card
//! per connected player. Pages place their content in design units between the bars, in one
//! arrangement for wide windows and one for tall ones.

use crate::art::Picture;
use crate::focus::{stepper, target};
use crate::glyph::{self, Glyph};
use crate::menu::control;
use crate::ports::Card;
use crate::settings::{Host, Page};
use crate::tokens::{self as ui, label, motion};
use alchemii_gui::ports::{Kind as PortKind, Port};
use rune::{Color as C, El, Tx, col, el, row};

/// A player's port, the card of what plays it, and what else the player has plugged in.
pub(crate) type Player = (Port, Card, Option<String>);

pub(crate) const TILE_RADIUS: f32 = 30.;
/// How much of the game the menu covers up.
const DIM: f32 = 0.62;
const PLAYER_H: f32 = 78.;
/// Player cards the bottom bar has room for.
const PLAYERS: usize = 4;
/// Kept free between the bars and the content.
const AIR: f32 = 18.;

/// The page's measures: `u` points per unit, the content's left edge and width, and the bars.
#[derive(Clone, Copy)]
pub(crate) struct Frame {
    pub w: f32,
    pub h: f32,
    pub u: f32,
    pub tall: bool,
    /// The content's left edge in points and its width in units.
    pub left: f32,
    pub width: f32,
    /// The bars' margins and heights in units.
    edge: f32,
    pub top: f32,
    pub bottom: f32,
}

/// The widths of the top bar's Close button and clock, and the space beside the clock.
const CLOSE: f32 = 176.;
const CLOCK: f32 = 168.;
const ASIDE: f32 = 16.;

impl Frame {
    /// Where something beside the clock ends, and the height of its middle, in points. A tall
    /// window has room above the bar's row instead.
    pub fn aside(self) -> Option<[f32; 2]> {
        let end = self.w - (self.edge + CLOSE + 24. + CLOCK + ASIDE) * self.u;
        (!self.tall).then_some([end, (self.top / 2. + 2.) * self.u])
    }

    /// `players` is `None` where the platform has no controller settings to show.
    pub fn new(w: f32, h: f32, players: Option<&[Player]>) -> Frame {
        let tall = ui::tall(w, h);
        // A tall window's players stand in two columns.
        let rows = players.map_or(0, |players| {
            let shown = players.len().clamp(1, PLAYERS);
            if tall { shown.div_ceil(2) } else { 1 }
        });
        let (width, u) = if tall {
            (520., (w / 560.).min(h / 1110.))
        } else {
            (900., ui::unit(w, h, 960.))
        };
        let edge = ((w / u - width) / 2.).min(63.);
        Frame {
            w,
            h,
            u,
            tall,
            left: (w - width * u) / 2.,
            width,
            edge,
            top: if tall { 128. } else { 108. },
            bottom: 28. + rows as f32 * (PLAYER_H + 12.),
        }
    }

    /// The units between the bars.
    pub fn room(&self) -> f32 {
        self.h / self.u - self.top - self.bottom - 2. * AIR
    }

    /// The top in points of content `height` units tall, centred between the bars.
    pub fn start(&self, height: f32) -> f32 {
        let room = self.h - (self.top + self.bottom) * self.u;
        self.top * self.u + (room - height * self.u) / 2.
    }

    /// The same with this many more units kept free under the top bar and over the bottom one.
    pub fn clear(&self, above: f32, below: f32) -> Frame {
        Frame {
            top: self.top + above,
            bottom: self.bottom + below,
            ..*self
        }
    }

    /// Room for content `height` units tall: where it starts, and its measures, smaller where
    /// it would not fit between the bars.
    pub fn fit(&self, height: f32) -> (Frame, f32) {
        let k = (self.room() / height).min(1.);
        let y = self.start(height * k);
        let u = self.u * k;
        let left = (self.w - self.width * u) / 2.;
        (Frame { u, left, ..*self }, y)
    }

    /// A rectangle in points from content units, `y` in points.
    pub fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> [f32; 4] {
        [self.left + x * self.u, y, w * self.u, h * self.u]
    }
}

pub(crate) fn place(e: El, [x, y, w, h]: [f32; 4]) -> El {
    e.absolute(x, y).size(w, h)
}

/// Text on a surface of the palette.
pub(crate) fn ink(text: impl Into<String>, size: f32, u: f32) -> El {
    label(text, size * u).color(C::srgb(ui::palette().ink))
}

pub(crate) fn muted(text: impl Into<String>, size: f32, u: f32) -> El {
    label(text, size * u).color(C::srgb(ui::palette().muted))
}

/// A surface that can be pressed, at `rect` in points with its corners' `radius`.
pub(crate) fn press<S: Host>(
    s: &S,
    e: El,
    rect: [f32; 4],
    radius: f32,
    u: f32,
    (key, name): (&str, &str),
    f: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let e = motion::glow(place(e, rect), [rect[2], rect[3]], radius, u);
    let e = target(s, e, key, rect, name, f);
    s.focus().round(radius);
    e
}

/// A pill-shaped button.
pub(crate) fn pill<S: Host>(
    s: &S,
    rect: [f32; 4],
    u: f32,
    key: &str,
    name: &str,
    f: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let (w, h) = (rect[2] / u, rect[3] / u);
    let size = if h > 58. { ui::BODY } else { ui::NOTE };
    let face = ui::pill(name, w, h, size, u).absolute(rect[0], rect[1]);
    let e = target(s, face, key, rect, name, f);
    s.focus().round(rect[3] / 2.);
    e
}

/// Where a pill would stand if there were something for it to do.
pub(crate) fn hollow(rect: [f32; 4], name: &str, u: f32) -> El {
    let colors = ui::palette();
    let base = C::srgb(if crate::theme::dark() {
        colors.base
    } else {
        colors.sky
    });
    place(el(), rect)
        .radius(rect[3] / 2.)
        .fill(base.alpha(0.45))
        .border(1.5 * u, C::srgb(colors.frame).alpha(0.7))
        .center()
        .child(label(name, ui::NOTE * u).color(C::srgb(colors.muted).alpha(0.75)))
}

/// Equal options on the same recessed track, with the selected option in the accent.
pub(crate) fn segments<S: Host, T: Copy + 'static>(
    s: &S,
    rect @ [x, y, w, h]: [f32; 4],
    u: f32,
    choices: &[(T, &str, &str, bool)],
    choose: fn(&mut S, T),
) -> Vec<El> {
    let colors = ui::palette();
    let inset = 4. * u;
    let width = (w - 2. * inset) / choices.len() as f32;
    let mut parts = vec![
        place(ui::sunk(el(), colors.field, u), rect)
            .radius(h / 2.)
            .border(ui::RIM * u, ui::rim()),
    ];
    for (i, &(value, key, title, chosen)) in choices.iter().enumerate() {
        let rect = [
            x + inset + i as f32 * width,
            y + inset,
            width,
            h - 2. * inset,
        ];
        let radius = rect[3] / 2.;
        let mut face = el().radius(radius).center();
        face = if chosen {
            ui::chosen(face, rect[3], u).child(ui::chosen_label(title, ui::NOTE * u))
        } else {
            face.child(label(title, ui::NOTE * u).color(C::srgb(colors.ink)))
        };
        let name = if chosen {
            format!("{title}, selected")
        } else {
            title.to_owned()
        };
        parts.push(press(
            s,
            face,
            rect,
            radius,
            u,
            (key, &name),
            move |s, _| choose(s, value),
        ));
    }
    parts
}

/// A glossy round badge of the accent colour with a white icon on it.
pub(crate) fn badge(icon: Glyph, size: f32, u: f32) -> El {
    let colors = ui::palette();
    ui::jewel(el().size(size * u, size * u), size * u, u)
        .radius(size * u / 2.)
        .center()
        .child(glyph::view(
            icon,
            size * 0.54 * u,
            C::WHITE,
            C::srgb(colors.accent),
        ))
}

/// A big tile: its badge over its name and a `line` on what it does, or beside the name where
/// the tile is flat.
pub(crate) fn tile<S: Host>(
    s: &S,
    rect: [f32; 4],
    u: f32,
    icon: Glyph,
    [badge_size, text]: [f32; 2],
    (key, name, line): (&str, &str, &str),
    f: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let flat = rect[2] > rect[3] * 1.7 && badge_size < 70.;
    let face = ui::raised(if flat { row() } else { col() }, ui::palette().face, u)
        .radius(TILE_RADIUS * u)
        .border(ui::RIM * u, ui::rim())
        .center()
        .gap(if flat { 10. } else { 8. } * u);
    let room = if flat {
        rect[2] - (badge_size + 10. + 20.) * u
    } else {
        rect[2] - 20. * u
    };
    let mut face = face.child(badge(icon, badge_size, u)).child(
        ink(name, ui::fitting(name, text, room / u), u)
            .max_w(room)
            .truncate(),
    );
    if !line.is_empty() {
        face = face.child(muted(line, 18., u).max_w(room).truncate());
    }
    press(s, face, rect, TILE_RADIUS * u, u, (key, name), f)
}

/// What pressing or stepping a [`Knob`] does.
pub(crate) enum Act<S> {
    /// One step on (true) or back, with a round button either side.
    Step(crate::focus::Step<S>),
    /// The same without the buttons: a press steps on.
    Turn(crate::focus::Step<S>),
    Press(crate::focus::Press<S>),
}

/// A setting's value on the page.
#[derive(Default)]
pub(crate) struct Knob<'a> {
    pub key: &'a str,
    /// What it sets, for the accessibility tree.
    pub name: &'a str,
    pub value: &'a str,
    pub size: f32,
    /// How full its track is, for a level.
    pub level: Option<f32>,
    /// Something else sets it.
    pub locked: bool,
    /// Changed and not saved yet.
    pub pending: bool,
    pub help: Option<&'a str>,
}

/// A sunk value, between two round buttons where it steps. Keys and pads step it with left
/// and right instead, so only the value takes the focus.
pub(crate) fn knob<S: Host>(
    s: &S,
    u: f32,
    knob: &Knob<'_>,
    rect: [f32; 4],
    act: Act<S>,
) -> Vec<El> {
    knob_in(s, u, knob, rect, [0.; 2], act)
}

/// [`knob`] in an element whose corner is at `shift` in the window.
pub(crate) fn knob_in<S: Host>(
    s: &S,
    u: f32,
    knob: &Knob<'_>,
    [x, y, w, h]: [f32; 4],
    shift: [f32; 2],
    act: Act<S>,
) -> Vec<El> {
    let colors = ui::palette();
    let pad = 8. * u;
    let round = h;
    let (vx, vw) = match (&act, knob.locked) {
        (Act::Step(_), false) => (x + round + pad, w - 2. * (round + pad)),
        _ => (x, w),
    };
    let fill = if knob.pending {
        colors.pending
    } else {
        colors.field
    };
    let mut value = ui::sunk(el(), fill, u)
        .absolute(vx, y)
        .size(vw, h)
        .radius(h / 2.)
        .border(ui::RIM * u, ui::rim())
        .center();
    if let Some(level) = knob.level {
        let inset = 5. * u;
        let full = vw - 2. * inset;
        let bar = h - 2. * inset;
        // Never narrower than its round ends; nothing at all at zero.
        let width = if level > 0. {
            (full * level).max(bar)
        } else {
            0.
        };
        value = value.child(
            el().key("level")
                .absolute(inset, inset)
                .size(width, bar)
                .radius(bar / 2.)
                .fill(C::srgb(colors.accent).alpha(0.42)),
        );
    }
    let ink_color = if knob.locked {
        colors.muted
    } else {
        colors.ink
    };
    let value = value.child(motion::page(
        label(knob.value, knob.size * u)
            .key(format!("value-{}", knob.value))
            .color(C::srgb(ink_color))
            .max_w(vw - 20. * u)
            .truncate(),
        u * 0.3,
    ));
    let value = match knob.help {
        Some(help) => value.help(help.to_owned()),
        None => value,
    };
    if knob.locked {
        return vec![value.key(knob.key.to_owned())];
    }
    let value = motion::glow(value, [vw, h], h / 2., u);
    let rect = [shift[0] + vx, shift[1] + y, vw, h];
    let step = match act {
        Act::Press(f) => {
            let e = target(s, value, knob.key, rect, knob.name, move |s, tx| f(s, tx));
            s.focus().round(h / 2.);
            return vec![e];
        }
        Act::Turn(step) => {
            let e = stepper(s, value, knob.key, rect, knob.name, move |s, on| {
                step(s, on)
            });
            s.focus().round(h / 2.);
            return vec![e];
        }
        Act::Step(step) => step,
    };
    let forward = step.clone();
    let value = stepper(s, value, knob.key, rect, knob.name, move |s, on| {
        forward(s, on)
    });
    s.focus().round(h / 2.);
    let button = |on: bool| {
        let sign = match (knob.level.is_some(), on) {
            (true, true) => "+",
            (true, false) => "−",
            (false, true) => "›",
            (false, false) => "‹",
        };
        let side = round / u;
        let step = step.clone();
        control(
            ui::pill(sign, side, side, ui::BODY, u)
                .key(format!("{}-{}", knob.key, if on { "next" } else { "prev" }))
                .absolute(if on { x + w - round } else { x }, y),
            &format!("{} {}", knob.name, if on { "next" } else { "previous" }),
            move |s: &mut S| crate::cue::stepped(on, || step(s, on)),
        )
    };
    vec![button(false), value, button(true)]
}

/// The paused game under the menu, darkened towards the bars.
pub(crate) fn dim(w: f32, h: f32) -> El {
    let base = C::srgb(ui::palette().bar_base);
    motion::overlay(
        el().absolute(0., 0.)
            .size(w, h)
            .key("home-overlay")
            .cursor(crate::art::NORMAL)
            .hit()
            .child(
                el().key("home-dim")
                    .size(w, h)
                    .absolute(0., 0.)
                    .linear_gradient(
                        std::f32::consts::PI,
                        [
                            (0., base.alpha(DIM + 0.16)),
                            (0.5, base.alpha(DIM - 0.08)),
                            (1., base.alpha(DIM + 0.16)),
                        ],
                    ),
            ),
    )
}

/// A line from the session (a slot command's answer, say) above the bottom bar.
pub(crate) fn status(text: &str, f: Frame) -> El {
    let u = f.u;
    let y = f.h - (f.bottom + 54.) * u;
    motion::page(
        el().key("home-status")
            .absolute(0., y)
            .size(f.w, 42. * u)
            .center()
            .child(
                el().h(42. * u)
                    .px(24. * u)
                    .radius(21. * u)
                    .fill(C::srgb(0x0c0d0f).alpha(0.86))
                    .center()
                    .child(
                        label(text, ui::NOTE * u)
                            .color(C::WHITE)
                            .max_w(f.w - (2. * f.edge + 48.) * u)
                            .truncate(),
                    ),
            ),
        u,
    )
}

/// Both bars around a page, sliding in from their edges.
pub(crate) fn bars<S: Host>(
    s: &S,
    f: Frame,
    title: (&str, &str, f32),
    players: Option<&[Player]>,
    open: fn(&mut S, Page, usize),
) -> [El; 2] {
    [
        motion::bar(top_bar(s, f, title), -f.top * f.u),
        motion::bar(bottom_bar(s, players, f, open), (f.bottom + 8.) * f.u),
    ]
}

/// `aside` is the width of what stands beside the clock.
fn top_bar<S: Host>(s: &S, f: Frame, (title, under, aside): (&str, &str, f32)) -> El {
    let u = f.u;
    let time = crate::clock::now().time();
    // Tall windows keep the row low, clear of a phone's camera and a window's buttons.
    let mid = if f.tall { f.top - 52. } else { f.top / 2. + 2. };
    let (close_w, close_h) = if f.tall { (132., 60.) } else { (CLOSE, 62.) };
    let close = [
        f.w - (f.edge + close_w) * u,
        (mid - close_h / 2.) * u,
        close_w * u,
        close_h * u,
    ];
    let clock_w = if f.tall { 0. } else { CLOCK };
    // A small macOS window's own buttons would lie on the house: the title starts after them.
    let start = if cfg!(target_os = "macos") && (mid - 31.) * u < 28. {
        f.edge.max(78. / u)
    } else {
        f.edge
    };
    let room = f.w / u - f.edge - start - 78. - close_w - clock_w - 24.;
    let room = if f.tall || aside == 0. {
        room
    } else {
        room - aside / u - ASIDE
    };
    let under = if f.tall && !under.is_empty() {
        format!("{time} · {under}")
    } else if f.tall {
        time.clone()
    } else {
        under.to_owned()
    };
    let mut bar = ui::bar(f.w, f.top * u, false, u)
        .key("home-top")
        .child(
            s.pic(Picture::House)
                .absolute(start * u, (mid - 31.) * u)
                .size(62. * u, 62. * u),
        )
        .child(
            ink(title, 32., u)
                .key("home-title")
                .max_w(room * u)
                .truncate()
                .absolute((start + 78.) * u, (mid - 33.) * u),
        )
        .child(
            muted(under, ui::CAPTION + 1., u)
                .max_w(room * u)
                .truncate()
                .absolute((start + 79.) * u, (mid + 7.) * u),
        );
    if !f.tall {
        bar = bar.child(
            row()
                .absolute(close[0] - (clock_w + 24.) * u, (mid - 24.) * u)
                .size(clock_w * u, 48. * u)
                .items_center()
                .justify_end()
                .child(ink(time, 34., u).key("home-clock")),
        );
    }
    let colors = ui::palette();
    let radius = close[3] / 2.;
    let face = ui::raised(row(), colors.face, u)
        .radius(radius)
        .border(ui::RIM * u, ui::rim())
        .center()
        .gap(10. * u)
        .child(glyph::view(
            Glyph::Cross,
            22. * u,
            C::srgb(colors.accent),
            C::srgb(colors.face),
        ))
        .child(ink("Close", ui::BODY, u));
    bar.child(press(
        s,
        face,
        close,
        radius,
        u,
        ("home-close", "Close"),
        |s: &mut S, _| s.leave(),
    ))
}

/// One card per connected player; pressing it opens that controller's page.
fn bottom_bar<S: Host>(
    s: &S,
    players: Option<&[Player]>,
    f: Frame,
    open: fn(&mut S, Page, usize),
) -> El {
    let u = f.u;
    let top = f.h - f.bottom * u;
    let mut bar = ui::bar(f.w, f.bottom * u, true, u)
        .absolute(0., top)
        .key("home-bottom");
    let Some(players) = players else {
        return bar;
    };
    let gap = 12.;
    let shown = players.len().clamp(1, PLAYERS);
    let columns = if f.tall { 2 } else { shown };
    let inner = f.w / u - 2. * f.edge;
    let width = ((inner - gap * (columns - 1) as f32) / columns as f32).min(280.);
    let across = shown.min(columns) as f32;
    let left = (f.w - (across * (width + gap) - gap) * u) / 2.;
    // The bar's children sit in its box; the focus needs the window's.
    let spot = |n: usize| {
        [
            left + (n % columns) as f32 * (width + gap) * u,
            (20. + (n / columns) as f32 * (PLAYER_H + gap)) * u,
            width * u,
            PLAYER_H * u,
        ]
    };
    let mut add = |n: usize, face: El, name: &str, page: Page| {
        let [x, y, w, h] = spot(n);
        let radius = ui::CARD_RADIUS * u;
        let face = ui::raised(face.size(w, h), ui::palette().face, u)
            .radius(radius)
            .border(ui::RIM * u, ui::rim())
            .absolute(x, y);
        let card = target(
            s,
            motion::glow(face, [w, h], radius, u),
            format!("home-player-{}", n + 1),
            [x, top + y, w, h],
            name,
            move |s: &mut S, _: &mut Tx| open(s, page, n + 1),
        );
        s.focus().round(radius);
        bar = std::mem::replace(&mut bar, el()).child(card);
    };
    if players.is_empty() {
        add(
            0,
            player_face(None, Glyph::Plus, "No controller", "Choose one", width, u),
            "No controller, choose one",
            Page::Controls,
        );
    }
    for (n, (port, card, other)) in players.iter().take(PLAYERS).enumerate() {
        let source = card.source.strip_prefix("Auto · ").unwrap_or(&card.source);
        // The card has the player's number already.
        let source = source.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ');
        // The compact player strip has room for the battery and one accessory.
        let extension = if card.motion_plus {
            Some("MotionPlus")
        } else {
            card.extension
                .as_deref()
                .filter(|extension| !matches!(*extension, "Auto extension" | "No extension"))
        };
        let line = [card.battery.as_deref(), extension]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        let line = match other {
            Some(other) => {
                format!("+ {}", other.strip_prefix("Auto · ").unwrap_or(other))
            }
            None if line.is_empty() => card.status.replace(" + keys", ""),
            None => line,
        };
        add(
            n,
            player_face(
                Some(port.index + 1),
                device(*port, card),
                source,
                &line,
                width,
                u,
            ),
            &format!("Player {}, {source}, {line}", port.index + 1),
            Page::Port(*port),
        );
    }
    bar
}

/// The icon of what plays a port.
pub(crate) fn device(port: Port, card: &Card) -> Glyph {
    let extension = card.extension.as_deref().unwrap_or_default();
    match card.tag {
        "KEYS" => Glyph::Keyboard,
        "PHONE" => Glyph::Phone,
        "WII" if extension.starts_with("Nunchuk") => Glyph::Nunchuk,
        "WII" if extension.starts_with("Classic") => Glyph::Classic,
        "WII" => Glyph::Remote,
        _ if port.kind == PortKind::GameCube => Glyph::GameCube,
        _ if !card.connected => Glyph::Remote,
        _ => Glyph::Pad,
    }
}

fn player_face(
    number: Option<usize>,
    icon: Glyph,
    name: &str,
    line: &str,
    width: f32,
    u: f32,
) -> El {
    let colors = ui::palette();
    let mut face = el();
    let mut x = 12.;
    if let Some(number) = number {
        face = face.child(
            el().absolute(x * u, 0.)
                .size(26. * u, PLAYER_H * u)
                .center()
                .child(label(number.to_string(), 34. * u).color(ui::accent_ink())),
        );
        x += 30.;
    }
    let text = x + 52.;
    face.child(
        glyph::view(icon, 44. * u, C::srgb(colors.ink), C::srgb(colors.face))
            .absolute(x * u, (PLAYER_H - 44.) / 2. * u),
    )
    .child(
        ink(name, ui::NOTE, u)
            .max_w((width - text - 14.) * u)
            .truncate()
            .absolute(text * u, 14. * u),
    )
    .child(
        muted(line, ui::fitting(line, ui::CAPTION, width - text - 14.), u)
            .max_w((width - text - 14.) * u)
            .truncate()
            .absolute(text * u, 42. * u),
    )
}

/// `lines` of text across the page, each centred, from `y` down in points.
pub(crate) fn centered(lines: &[String], size: f32, w: f32, y: f32, u: f32) -> El {
    let step = size * 1.35 * u;
    let mut all = el()
        .key(format!("lines-{y}"))
        .absolute(0., y)
        .size(w, step * lines.len() as f32);
    for (n, line) in lines.iter().enumerate() {
        all = all.child(ui::centered(line, size, w, n as f32 * step, u));
    }
    all
}

/// What a page shows while there is nothing on it: an icon over a line or two, in the middle
/// of what the title and the accent line leave.
pub(crate) fn nothing(sheet: &ui::Sheet, icon: Glyph, text: &str, top: f32) -> [El; 2] {
    let u = sheet.u;
    let text = lines(text, ui::BODY, sheet.width(620.));
    let height = 96. + 22. + text.len() as f32 * ui::BODY * 1.35;
    let y = top + (sheet.line() - top - height * u) / 2.;
    [
        badge(icon, 96., u).absolute((sheet.w - 96. * u) / 2., y),
        centered(&text, ui::BODY, sheet.w, y + 118. * u, u),
    ]
}

/// The buttons beside a list, or under it in a tall window, that scroll it. `rest` tells
/// whether there is more before and after what shows.
pub(crate) fn scrollers<S: Host>(
    s: &S,
    u: f32,
    [before, after]: [[f32; 4]; 2],
    rest: [bool; 2],
    turn: fn(&mut S, i32),
) -> Vec<El> {
    [
        (rest[0], before, "list-up", "↑", 1),
        (rest[1], after, "list-down", "↓", -1),
    ]
    .into_iter()
    .filter(|(more, ..)| *more)
    .map(|(_, rect, key, sign, lines)| {
        pill(s, rect, u, key, sign, move |s: &mut S, _| turn(s, lines))
    })
    .collect()
}

/// A question's answer: its key, its name and what it does.
pub(crate) type Answer<'a, S> = (String, &'a str, Box<dyn Fn(&mut S, &mut Tx)>);

/// Asks before something that can't be undone, on a card over the page. The answer that
/// changes nothing comes first and has the focus; only the answers can be reached.
pub(crate) fn question<S: Host, const N: usize>(
    s: &S,
    [w, h]: [f32; 2],
    u: f32,
    (icon, title, text): (Glyph, &str, &str),
    answers: [Answer<'_, S>; N],
) -> El {
    const PAD: f32 = 26.;
    s.focus().begin();
    let width = if ui::tall(w, h) { 500. } else { 640. };
    let title = lines(title, 30., width - 50.);
    let text = lines(text, 20., width - 60.);
    let (title_h, text_h) = (title.len() as f32 * 36., text.len() as f32 * 28.);
    let height = 29. + 66. + 9. + title_h + 9. + text_h + 22. + 62. + PAD;
    let rect = [
        (w - width * u) / 2.,
        (h - height * u) / 2.,
        width * u,
        height * u,
    ];
    let card = ui::raised(place(col(), rect), ui::palette().face, u)
        .radius(TILE_RADIUS * u)
        .border(ui::RIM * u, ui::rim())
        .key("home-question")
        .items_center()
        .gap(9. * u)
        .child(el().h(20. * u))
        .child(badge(icon, 66., u))
        .child(
            col()
                .items_center()
                .children(title.into_iter().map(|line| ink(line, 30., u))),
        )
        .child(
            col()
                .items_center()
                .gap(4. * u)
                .children(text.into_iter().map(|line| muted(line, 20., u))),
        );
    let count = N as f32;
    let button = (width - 2. * PAD - 14. * (count - 1.)) / count;
    let mut dialog = el().absolute(0., 0.).size(w, h).child(card);
    for (n, (key, name, does)) in answers.into_iter().enumerate() {
        let spot = [
            rect[0] + (PAD + n as f32 * (button + 14.)) * u,
            rect[1] + rect[3] - (62. + PAD) * u,
            button * u,
            62. * u,
        ];
        dialog = dialog.child(pill(s, spot, u, &key, name, does));
    }
    motion::overlay(
        el().key("home-ask")
            .absolute(0., 0.)
            .size(w, h)
            .fill(C::srgb(0).alpha(0.5))
            .cursor(crate::art::NORMAL)
            .hit()
            .child(motion::dialog(dialog)),
    )
}

/// `text` on as many lines of about the same length as `room` needs at `size`, for text that is
/// centred line by line. All in the page's own units.
pub(crate) fn lines(text: &str, size: f32, room: f32) -> Vec<String> {
    let across = (room / (size * 0.52)) as usize;
    let mut lines = vec![String::new()];
    let count = text.chars().count().div_ceil(across).max(1);
    // Lines of about the same length, never longer than there is room for.
    let even = (text.chars().count() / count + 6).min(across);
    for word in text.split(' ') {
        let last = lines.last_mut().expect("starts with one");
        if !last.is_empty() && last.chars().count() + word.chars().count() >= even {
            lines.push(word.to_owned());
        } else {
            if !last.is_empty() {
                last.push(' ');
            }
            last.push_str(word);
        }
    }
    lines
}
