//! Shared measurements in design units. Scale once at the view boundary with `unit`.
//! Keep the game stats in points so changing the window doesn't change the chosen text size.

use crate::theme::{self, Accent};
pub mod motion;
use rune::{Color as C, El, Shadow, el, text};
use std::f32::consts::PI;

/// Points per unit of a page whose content is `width` units across, 795 tall.
pub fn unit(w: f32, h: f32, width: f32) -> f32 {
    (w / width).min(h / 795.)
}

/// A window so much taller than wide that its pages stack: a phone held upright.
pub fn tall(w: f32, h: f32) -> bool {
    w < h * 0.85
}

/// A page over a strip of buttons under an accent line: a game's page, the message board,
/// the games folders, the save data. It works out how the buttons stand, in as many rows as
/// they need, and what they leave for the content.
#[derive(Clone, Copy, Debug)]
pub struct Sheet {
    pub w: f32,
    pub h: f32,
    /// Points per unit.
    pub u: f32,
    pub tall: bool,
    count: usize,
    across: usize,
    button: f32,
    gap: f32,
    /// Smaller buttons in a second place under the others.
    more: usize,
    /// How much a line under the small buttons takes.
    note: f32,
}

/// A large button, and a small one under it.
const MAIN: [f32; 2] = [300., 76.];
const SMALL: [f32; 2] = [176., 46.];

impl Sheet {
    /// For `count` buttons of at least `narrowest` units.
    pub fn new(w: f32, h: f32, count: usize, narrowest: f32) -> Sheet {
        let tall = tall(w, h);
        let u = if tall {
            (w / 560.).min(h / 1000.)
        } else {
            unit(w, h, 820.)
        };
        let count = count.max(1);
        let room = w / u - 52.;
        // They close up before they start a second row.
        let share = |across: usize, gap: f32| (room - gap * (across - 1) as f32) / across as f32;
        let (across, gap) = if !tall && share(count, 23.) >= PILL_W {
            (count, 23.)
        } else if !tall && share(count, 16.) >= narrowest {
            (count, 16.)
        } else if tall {
            (count.min(2), 16.)
        } else {
            (count.div_ceil(2), 16.)
        };
        let button = share(across, gap).min(PILL_W);
        Sheet {
            w,
            h,
            u,
            tall,
            count,
            across,
            button,
            gap,
            more: 0,
            note: 0.,
        }
    }

    /// For a page whose one or two `main` buttons are large, over `more` small ones,
    /// and over a line of text where `noted`.
    pub fn main(w: f32, h: f32, main: usize, more: usize, noted: bool) -> Sheet {
        let sheet = Sheet::new(w, h, 1, PILL_W);
        let gap = if sheet.tall { 16. } else { 34. };
        let main = main.max(1);
        let room = (w / sheet.u - 52. - gap * (main - 1) as f32) / main as f32;
        Sheet {
            count: main,
            across: main,
            button: room.min(MAIN[0]),
            gap,
            more,
            note: if noted { CAPTION * 1.35 + 8. } else { 0. },
            ..sheet
        }
    }

    /// How tall the buttons are, in units.
    fn height(&self) -> f32 {
        if self.more == 0 { PILL_H } else { MAIN[1] }
    }

    /// The rows of small buttons: how many stand side by side, and how wide they are.
    fn small(&self) -> (usize, f32) {
        if self.tall && self.more > 2 {
            (2, self.button.min(SMALL[0] + 24.))
        } else {
            let count = self.more.max(1) as f32;
            let room = (self.w / self.u - 40. - 12. * (count - 1.)) / count;
            (self.more, SMALL[0].min(room))
        }
    }

    /// The small button `index`, in points.
    pub fn more(&self, index: usize) -> [f32; 4] {
        let (across, width) = self.small();
        let (row, at) = (index / across, index % across);
        let here = across.min(self.more - row * across) as f32;
        let x = (at as f32 - here / 2.) * (width + 12.) + 6.;
        let y = self.pads()[0] + MAIN[1] + 16. + row as f32 * (SMALL[1] + 12.);
        [
            self.w / 2. + x * self.u,
            self.line() + y * self.u,
            width * self.u,
            SMALL[1] * self.u,
        ]
    }

    /// The top of the line under the small buttons, in points.
    pub fn note(&self) -> f32 {
        self.h - (self.pads()[1] + self.note - 8.) * self.u
    }

    fn rows(&self) -> usize {
        self.count.div_ceil(self.across)
    }

    /// Above the first row of buttons and below the last.
    fn pads(&self) -> [f32; 2] {
        if self.more > 0 {
            [28., 24.]
        } else if self.rows() == 1 {
            [47., 83.]
        } else {
            [36., 32.]
        }
    }

    /// The accent line's top in points.
    pub fn line(&self) -> f32 {
        let rows = self.rows() as f32;
        let [above, below] = self.pads();
        let small = if self.more == 0 {
            0.
        } else {
            4. + self.more.div_ceil(self.small().0) as f32 * (SMALL[1] + 12.)
        };
        self.h - (above + rows * (self.height() + 14.) - 14. + small + self.note + below) * self.u
    }

    /// Where the button `index` stands, in points. A short last row is centred.
    pub fn button(&self, index: usize) -> [f32; 4] {
        let (row, at) = (index / self.across, index % self.across);
        let here = self.across.min(self.count - row * self.across) as f32;
        let step = self.button + self.gap;
        let x = (at as f32 - here / 2.) * step + self.gap / 2.;
        let y = self.pads()[0] + row as f32 * (PILL_H + 14.);
        [
            self.w / 2. + x * self.u,
            self.line() + y * self.u,
            self.button * self.u,
            self.height() * self.u,
        ]
    }

    /// How wide content may be, in units, when it would like `width`.
    pub fn width(&self, width: f32) -> f32 {
        width.min(self.w / self.u - 40.)
    }

    /// How wide a list is that has its scroll buttons beside it, or under it in a tall window.
    pub fn list(&self) -> f32 {
        if self.tall {
            self.width(500.)
        } else {
            (self.w / self.u - 2. * 76.).min(688.)
        }
    }

    /// The top in points of content `height` units tall, in the middle of the room over the
    /// line.
    pub fn top(&self, height: f32) -> f32 {
        ((self.line() - height * self.u) / 2.).max(GAP * self.u)
    }

    /// A rectangle in points around the page's middle: `x` in units from it, `y` in points.
    pub fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> [f32; 4] {
        [self.w / 2. + x * self.u, y, w * self.u, h * self.u]
    }

    /// The strip and its line.
    pub fn strip(&self, root: El) -> El {
        let top = self.line();
        root.child(
            strip(el().key("footer"))
                .size(self.w, self.h - top)
                .absolute(0., top),
        )
        .child(rule(self.w, self.u).absolute(0., top))
    }
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub sky: u32,
    pub paper: u32,
    pub accent: u32,
    pub glow: u32,
    pub text: u32,
    pub ink: u32,
    pub muted: u32,
    pub frame: u32,
    pub pending: u32,
    pub bar_top: u32,
    pub bar_base: u32,
    pub face: u32,
    pub base: u32,
    pub glass: u32,
    pub field: u32,
}

const LIGHT: Palette = Palette {
    sky: 0xe8eef2,
    paper: 0xfbfeff,
    accent: 0x13baf1,
    glow: 0x26c4fe,
    text: 0x455f71,
    ink: 0x263e51,
    muted: 0x596e7c,
    frame: 0xa7b4bd,
    pending: 0xdaf5ff,
    bar_top: 0x52606d,
    bar_base: 0x142432,
    face: 0xffffff,
    base: 0xd5e3e9,
    glass: 0xd2d2d4,
    field: 0xffffff,
};
/// The light surfaces with the lights turned down: the same light from above, so every surface
/// that shades from one stop to another in the light does so in the dark, in the same order
/// ([`dusk`], and the test beside it). The page itself is darker still, which sets the raised
/// surfaces off. Text, rims and glows are lighter than what they stand on, on purpose.
const DARK: Palette = Palette {
    sky: 0x0b0c0d,
    paper: 0x15161a,
    accent: 0x2bbcea,
    glow: 0x65e7ff,
    text: 0xe6e8eb,
    ink: 0xffffff,
    muted: 0xa9adb4,
    frame: 0x4a4d53,
    pending: 0x0d3c4f,
    bar_top: 0x2a2b2e,
    bar_base: 0x1a1b1d,
    face: 0x3b3d40,
    base: 0x242527,
    glass: 0x0f1011,
    field: 0x1b1c1e,
};

/// A grey of the light surfaces, 0–1, as it looks with the lights turned down.
pub fn dusk(light: f32) -> f32 {
    0.24 * ((light - 0.62) / 0.38).max(0.).powf(1.3)
}

/// An accent, its glow, and the fill of a pending value, for the light and the dark surfaces.
const fn tints(accent: Accent) -> [[u32; 3]; 2] {
    match accent {
        Accent::Blue => [
            [LIGHT.accent, LIGHT.glow, LIGHT.pending],
            [DARK.accent, DARK.glow, DARK.pending],
        ],
        Accent::Red => [
            [0xe5383f, 0xff6a70, 0xffe3e4],
            [0xee3a48, 0xff7680, 0x541019],
        ],
        Accent::Green => [
            [0x3fb52e, 0x5fdc46, 0xe1f8dc],
            [0x62cf3a, 0xa2f57b, 0x1c4712],
        ],
        Accent::Orange => [
            [0xf28c1b, 0xffab45, 0xffeed9],
            [0xf79a2c, 0xffc06e, 0x51300a],
        ],
        Accent::Pink => [
            [0xec5ea8, 0xff86c4, 0xffe5f2],
            [0xf267b0, 0xff9fd2, 0x501838],
        ],
        Accent::Purple => [
            [0x8b63e0, 0xa987ff, 0xece4ff],
            [0x9d78f2, 0xc3a8ff, 0x32225c],
        ],
        Accent::Silver => [
            [0x8794a0, 0xa9b6c2, 0xe6ebef],
            [0xaab4be, 0xdce4eb, 0x343a41],
        ],
    }
}

const PALETTES: [[Palette; Accent::ALL.len()]; 2] = {
    let mut all = [[LIGHT; Accent::ALL.len()], [DARK; Accent::ALL.len()]];
    let mut n = 0;
    while n < Accent::ALL.len() {
        let mut dark = 0;
        while dark < 2 {
            let [accent, glow, pending] = tints(Accent::ALL[n])[dark];
            let colors = &mut all[dark][n];
            colors.accent = accent;
            colors.glow = glow;
            colors.pending = pending;
            dark += 1;
        }
        n += 1;
    }
    all
};

pub fn palette() -> &'static Palette {
    &PALETTES[usize::from(theme::dark())][theme::accent() as usize]
}

/// The channel grid and its full-size preview use neutral silver surfaces.
pub fn channel_palette() -> &'static Palette {
    const SILVER: [[Palette; Accent::ALL.len()]; 2] = {
        let mut all = PALETTES;
        let mut n = 0;
        while n < Accent::ALL.len() {
            let light = &mut all[0][n];
            light.sky = 0xf8f8f8;
            light.paper = 0xf2f2f3;
            light.frame = 0xb3b3b5;
            light.base = 0xe7e7ea;
            let dark = &mut all[1][n];
            dark.sky = 0x131415;
            dark.paper = 0x101112;
            dark.base = 0x292a2c;
            n += 1;
        }
        all
    };
    &SILVER[usize::from(theme::dark())][theme::accent() as usize]
}

fn white(alpha: f32) -> C {
    C::WHITE.alpha(alpha)
}

fn black(alpha: f32) -> C {
    C::srgb(0).alpha(alpha)
}

/// The soft shadow something casts `depth` units below itself.
pub fn shadow(e: El, depth: f32, u: f32) -> El {
    if theme::dark() {
        e.shadow(depth * 1.4 * u, depth * 4.5 * u, black(0.8))
    } else {
        e.shadow(depth * u, depth * 2. * u, C::srgba(0x14243246))
    }
}

/// A surface lit from above: a button, a card.
pub fn raised(e: El, fill: u32, u: f32) -> El {
    let e = e
        .fill(C::srgb(fill))
        .gradient(C::srgb(fill), C::srgb(palette().base));
    shadow(lit(e, u), 3., u)
}

/// The thin line of light along a surface's upper edge. White surfaces have no room for it.
fn lit(e: El, u: f32) -> El {
    if theme::dark() {
        e.box_shadow(inset(1.4 * u, 1. * u, white(0.13)))
    } else {
        e
    }
}

/// A surface sunk into its page: a value, a track.
pub fn sunk(e: El, fill: u32, u: f32) -> El {
    let shade = if theme::dark() {
        black(0.5)
    } else {
        C::srgba(0x14243238)
    };
    e.fill(C::srgb(fill))
        .box_shadow(inset(2. * u, 5. * u, shade))
}

fn inset(y: f32, blur: f32, color: C) -> Shadow {
    Shadow {
        y,
        blur,
        color,
        inset: true,
        ..Shadow::default()
    }
}

/// What a channel tile adds around its finished face, `[w, h]` in points: in the dark, the
/// edge that sets it off from the page.
pub fn tile_frame(e: El, [w, h]: [f32; 2], empty: bool, u: f32) -> El {
    if empty || !theme::dark() {
        return e;
    }
    shadow(e, 3., u).child(lit(
        el().key("edge")
            .absolute(2. * u, 2. * u)
            .size(w, h)
            .radius((TILE_RADIUS - 2.) * u),
        u,
    ))
}

/// The accent line along a bar's edge. Controls and text keep at least [`GAP`] away from it
/// (`screens.rs` checks every element with this key).
pub fn rule(w: f32, u: f32) -> El {
    el().key("rule")
        .size(w, RULE * u)
        .fill(C::srgb(palette().accent))
}

/// The face of a bar across the page.
fn strip(e: El) -> El {
    let colors = palette();
    let (top, base) = if theme::dark() {
        (colors.bar_top, colors.bar_base)
    } else {
        (colors.face, colors.base)
    };
    e.fill(C::srgb(base)).gradient(C::srgb(top), C::srgb(base))
}

/// One of HOME's bars along the top or the `bottom` of the window, `[w, h]` in points, under or
/// over its accent rule.
pub fn bar(w: f32, h: f32, bottom: bool, u: f32) -> El {
    let y = if bottom { 1. } else { -1. };
    let shade = black(if theme::dark() { 0.6 } else { 0.35 });
    strip(el())
        .size(w, h)
        .absolute(0., 0.)
        .shadow(-y * 6. * u, 26. * u, shade)
        .child(rule(w, u).absolute(0., if bottom { 0. } else { h - RULE * u }))
}

/// A round accent-coloured surface `size` points across, lit from above.
pub fn jewel(e: El, size: f32, u: f32) -> El {
    gem(e, palette().accent, palette().glow, size, u)
}

/// The chosen option's surface: [`jewel`] with [`chosen_label`]'s words on it, a little deeper
/// where white needs it, and even behind them. Its gloss stays.
pub fn chosen(e: El, size: f32, u: f32) -> El {
    let colors = palette();
    let Some(color) = shade(colors.accent) else {
        return jewel(e, size, u);
    };
    let color = C::srgb(color);
    let (gloss, deep) = shine(color, colors.glow);
    polished(e, size, u)
        .fill(color)
        .linear_gradient(PI, [(0., gloss), (0.34, color), (0.6, color), (1., deep)])
}

/// The words on [`chosen`]: bold, and dark on the accents that are too bright for white.
pub fn chosen_label(t: impl Into<String>, size: f32) -> El {
    words(t, size, 700.).color(chosen_ink())
}

/// The colour of [`chosen_label`]'s words.
pub fn chosen_ink() -> C {
    match shade(palette().accent) {
        Some(_) => C::WHITE,
        None => C::srgb(DARK_WORDS),
    }
}

const DARK_WORDS: u32 = 0x10_1c24;

/// The accent for words on a page's own surfaces.
pub fn accent_ink() -> C {
    if theme::dark() {
        C::srgb(palette().accent)
    } else {
        let accent = palette().accent;
        C::srgb(shade(accent).unwrap_or(accent))
    }
}

/// How bright a colour is to the eye, 0 to 1, and its three parts of light.
fn light(hex: u32) -> (f32, [f32; 3]) {
    let [_, parts @ ..] = hex.to_be_bytes();
    let parts = parts.map(|part| {
        let part = f32::from(part) / 255.;
        if part <= 0.040_45 {
            part / 12.92
        } else {
            ((part + 0.055) / 1.055).powf(2.4)
        }
    });
    let [r, g, b] = parts;
    (0.2126 * r + 0.7152 * g + 0.0722 * b, parts)
}

/// `hex`, or a shade of it on which large, bold white words stand out 3 to 1. None where that
/// would take more than a third of its light, which leaves it muddy.
fn shade(hex: u32) -> Option<u32> {
    const BRIGHTEST: f32 = 1.05 / 3.05 - 0.05;
    let (bright, parts) = light(hex);
    if bright <= BRIGHTEST {
        return Some(hex);
    }
    if BRIGHTEST < bright * 0.66 {
        return None;
    }
    let [r, g, b] = parts.map(|part| {
        let part = part * BRIGHTEST / bright;
        let part = if part <= 0.003_130_8 {
            part * 12.92
        } else {
            1.055 * part.powf(1. / 2.4) - 0.055
        };
        (part * 255.).round() as u8
    });
    Some(u32::from_be_bytes([0, r, g, b]))
}

/// `accent`'s own colour as a round surface, for choosing it.
pub fn swatch(e: El, accent: Accent, size: f32, u: f32) -> El {
    let [color, glow, _] = tints(accent)[usize::from(theme::dark())];
    gem(e, color, glow, size, u)
}

fn gem(e: El, color: u32, glow: u32, size: f32, u: f32) -> El {
    let color = C::srgb(color);
    let (gloss, deep) = shine(color, glow);
    polished(e, size, u)
        .fill(color)
        .linear_gradient(PI, [(0., gloss), (0.5, color), (1., deep)])
}

/// A gem's lightest and darkest colour, at its top and bottom.
fn shine(color: C, glow: u32) -> (C, C) {
    (
        C::srgb(glow).mix(C::WHITE, 0.35),
        color.mix(black(1.), if theme::dark() { 0.32 } else { 0.22 }),
    )
}

/// The light along a gem's edges and its shadow.
fn polished(e: El, size: f32, u: f32) -> El {
    e.box_shadow(inset(size * 0.03, size * 0.03, white(0.6)))
        .box_shadow(inset(-size * 0.04, size * 0.08, black(0.25)))
        .shadow(
            2. * u,
            7. * u,
            black(if theme::dark() { 0.6 } else { 0.28 }),
        )
}

/// The shine over a picture `[w, h]` points large.
pub fn gloss(w: f32, h: f32, radius: f32, u: f32) -> El {
    el().key("gloss")
        .absolute(0., 0.)
        .size(w, h)
        .radius(radius)
        .linear_gradient(
            PI,
            [
                (0., white(0.22)),
                (0.42, white(0.05)),
                (0.44, white(0.)),
                (1., white(0.)),
            ],
        )
        .box_shadow(inset(1.5 * u, 2. * u, white(0.35)))
        .box_shadow(inset(-3. * u, 8. * u, black(0.35)))
}

/// A quiet surface that groups small controls over the game.
pub fn tray(e: El, u: f32) -> El {
    let colors = palette();
    let dark = theme::dark();
    let fill = C::srgb(if dark { colors.bar_base } else { colors.paper });
    shadow(
        e.fill(fill.alpha(if dark { 0.9 } else { 0.94 }))
            .border(RIM * u, rim()),
        3.,
        u,
    )
}

/// A control's edge at rest: thin, with only a breath of the accent, so that the bright ring
/// of the one pointed at or focused stands out.
pub fn rim() -> C {
    let colors = palette();
    C::srgb(colors.frame).mix(C::srgb(colors.accent), 0.22)
}

/// A page's backdrop.
pub fn backdrop(e: El, colors: &Palette) -> El {
    e.fill(C::srgb(colors.sky))
        .gradient(C::srgb(colors.sky), C::srgb(colors.paper))
}

/// Eight dots in a ring with one lit, 24 units across: what turns while something is loading.
pub fn dots(a: f32) -> El {
    let accent = C::srgb(channel_palette().accent);
    (0..8).fold(el().size(24. * a, 24. * a), |dots, i| {
        let angle = i as f32 * std::f32::consts::TAU / 8.;
        dots.child(
            el().size(5. * a, 5. * a)
                .radius(2.5 * a)
                .absolute((9.5 + 9. * angle.sin()) * a, (9.5 - 9. * angle.cos()) * a)
                .fill(accent.alpha(match (8 - i) % 8 {
                    0 => 1.,
                    1 => 0.6,
                    2 => 0.35,
                    _ => 0.15,
                })),
        )
    })
}

/// The macOS title bar in points: the scene draws under it, AppKit drags the window by it and
/// its buttons sit at the left.
#[cfg(target_os = "macos")]
pub const TITLE_BAR: f32 = 32.;

pub const DIM: f32 = 0.69;

pub const CLOCK: f32 = 56.;
pub const TITLE: f32 = 42.;
pub const DATE: f32 = 32.;
pub const LARGE: f32 = 28.;
pub const TILE_TEXT: f32 = 26.;
pub const BODY: f32 = 24.;
pub const ACTION: f32 = 23.;
pub const NOTE: f32 = 21.;
pub const CAPTION: f32 = 17.;
pub const STATS: [f32; 3] = [12., 16., 22.];

pub const GAP: f32 = 8.;
pub const RULE: f32 = 3.;
pub const BORDER: f32 = 2.5;
/// The width of [`rim`].
pub const RIM: f32 = 1.5;
pub const TILE_W: f32 = 256.;
pub const TILE_H: f32 = 140.;
pub const TILE_RADIUS: f32 = 18.;
pub const TILE_GAP: f32 = 14.;
pub const TILE_ROW_GAP: f32 = 12.;
pub const CARD_RADIUS: f32 = 24.;
pub const PILL_W: f32 = 242.;
pub const PILL_H: f32 = 62.;

pub fn label(t: impl Into<String>, size: f32) -> El {
    words(t, size, 500.)
}

fn words(t: impl Into<String>, size: f32, weight: f32) -> El {
    let mut style = rune::tok::type_::TITLE;
    style.size = size;
    style.weight = weight;
    style.line_height = size * 1.2;
    text(t.into()).font(style).color(C::srgb(palette().text))
}

pub fn centered(t: &str, size: f32, w: f32, y: f32, u: f32) -> El {
    let color = if size <= NOTE {
        palette().muted
    } else {
        palette().text
    };
    el().size(w, size * 1.35 * u)
        .absolute(0., y)
        .center()
        .child(
            label(t, size * u)
                .color(C::srgb(color))
                .max_w(w - 64. * u)
                .truncate(),
        )
}

/// `size`, or smaller where `text` wouldn't fit in `room` at it; never so small that it is
/// hard to read. An estimate from the letters' usual widths.
pub fn fitting(text: &str, size: f32, room: f32) -> f32 {
    let ems: f32 = text
        .chars()
        .map(|c| match c {
            'i' | 'j' | 'l' | 'I' | '.' | ',' | ':' | '\'' | '|' => 0.27,
            ' ' | 'f' | 't' | 'r' | '-' | '(' | ')' => 0.36,
            'm' | 'w' | 'M' | 'W' => 0.88,
            c if c.is_uppercase() => 0.7,
            _ => 0.59,
        })
        .sum();
    size * (room / (ems * size)).clamp(0.68, 1.)
}

pub fn pill(name: &str, width: f32, height: f32, size: f32, u: f32) -> El {
    let radius = height * 0.5 * u;
    let face = raised(el().size(width * u, height * u), palette().face, u)
        .radius(radius)
        .border(RIM * u, rim())
        .center()
        .child(
            label(name, fitting(name, size, width - 24.) * u)
                .color(C::srgb(palette().ink))
                .max_w((width - 24.) * u)
                .truncate(),
        );
    motion::glow(face, [width * u, height * u], radius, u)
}

pub fn ring([x, y, w, h]: [f32; 4], radius: f32, u: f32) -> El {
    let pad = 5. * u;
    el().key("focus-ring")
        .absolute(x - pad, y - pad)
        .size(w + 2. * pad, h + 2. * pad)
        .radius(radius + pad)
        .border(3.5 * u, C::srgb(palette().glow))
        .shadow_outside()
        .shadow(0., 16. * u, C::srgb(palette().glow).alpha(0.8))
}

pub use motion::interactive;

#[cfg(test)]
mod tests {
    use super::*;

    fn grey(hex: u32) -> f32 {
        let [_, r, g, b] = hex.to_be_bytes();
        (f32::from(r) * 0.3 + f32::from(g) * 0.59 + f32::from(b) * 0.11) / 255.
    }

    #[test]
    fn the_chosen_options_words_stand_out_on_every_accent() {
        for accent in Accent::ALL {
            for [color, ..] in tints(accent) {
                let bright = |hex| super::light(hex).0 + 0.05;
                let (contrast, least) = match shade(color) {
                    Some(shade) => (1.05 / bright(shade), 3.),
                    None => (bright(color) / bright(DARK_WORDS), 4.5),
                };
                assert!(contrast >= least, "{} {color:x}: {contrast}", accent.name());
            }
        }
    }

    #[test]
    fn dark_surfaces_shade_the_way_the_light_ones_do() {
        for (light, dark) in [(LIGHT.face, DARK.face), (LIGHT.base, DARK.base)] {
            assert!((dusk(grey(light)) - grey(dark)).abs() < 0.02, "{dark:x}");
        }
        for look in [&LIGHT, &DARK] {
            assert!(grey(look.face) > grey(look.base) + 0.05);
            assert!(grey(look.sky) < grey(look.paper));
        }
        assert!(grey(DARK.bar_top) > grey(DARK.bar_base) + 0.05);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod sheet_tests {
    use super::*;

    /// Buttons, each of at least a width, keep apart, inside the window and below the line.
    fn apart(what: &str, sheet: &Sheet, all: &[[f32; 4]], narrowest: f32) {
        let (u, line) = (sheet.u, sheet.line());
        let near = GAP * u;
        for (n, &[x, y, bw, bh]) in all.iter().enumerate() {
            let what = format!("button {n} of {what}");
            assert!(bw >= narrowest * u - 0.1, "{what} is too narrow");
            assert!(
                x >= near && x + bw <= sheet.w - near,
                "{what} leaves the window"
            );
            assert!(y >= line + (RULE + GAP) * u, "{what} is at the line");
            assert!(y + bh <= sheet.h - near, "{what} is at the window's edge");
            for &[ox, oy, ow, oh] in &all[..n] {
                let apart = (x - ox - ow)
                    .max(ox - x - bw)
                    .max(y - oy - oh)
                    .max(oy - y - bh);
                assert!(apart >= near, "{what} touches another");
            }
        }
        // Content keeps most of the window.
        assert!(line > sheet.h * 0.5, "{what}");
    }

    /// A page's strip has room for as many buttons as any page may come to have.
    #[test]
    fn a_strip_holds_up_to_six_buttons_at_every_window_shape() {
        for (shape, w, h) in crate::design::SHAPES {
            for count in 1..=6 {
                let sheet = Sheet::new(w, h, count, 172.);
                let all: Vec<_> = (0..count).map(|n| sheet.button(n)).collect();
                apart(&format!("{count} at {shape}"), &sheet, &all, 172.);
            }
        }
    }

    /// As above, for one or two large buttons over small ones.
    #[test]
    fn a_strip_holds_large_and_small_buttons_at_every_window_shape() {
        for (shape, w, h) in crate::design::SHAPES {
            for (main, more) in [(1, 1), (2, 1), (2, 2), (2, 3), (2, 4)] {
                let sheet = Sheet::main(w, h, main, more, true);
                let all: Vec<_> = (0..main)
                    .map(|n| sheet.button(n))
                    .chain((0..more).map(|n| sheet.more(n)))
                    .collect();
                apart(&format!("{main} and {more} at {shape}"), &sheet, &all, 170.);
            }
        }
    }
}
