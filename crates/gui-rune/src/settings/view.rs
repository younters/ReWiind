//! How the settings pages look: the shared frame around groups of blocks. A block knows its
//! height, so a page is measured first and then centred between the bars, a little smaller
//! where a window is too low for it. Wide windows put a setting's name beside its value, tall
//! ones put it above.

use super::{
    CHOICES_PER_PAGE, Host, Page, ROWS_PER_PAGE, Settings, controllers, controls_page_pending,
    port_key, port_view, with,
};
use crate::controllers::Field;
use crate::cue::{self, Cue};
use crate::focus::target;
use crate::frame::{self, Act, Frame, Knob, ink, knob, muted, place};
use crate::glyph::{self, Glyph};
use crate::host::dsu::{DsuServerConfig, DsuTargetKind, MAX_SERVERS};
use crate::panels::Kind;
use crate::theme::{self, Accent, Appearance};
use crate::tokens::{self as ui, label, motion};
use alchemii_gui::display::Row;
use alchemii_gui::ports::{Kind as PortKind, Port, Source};
use rune::{Color as C, El, Tx, el, row};
use std::rc::Rc;

type Draw<'a> = Box<dyn FnOnce(Frame, f32) -> Vec<El> + 'a>;

/// A part of a page `height` units tall, drawn at a top in points.
pub(crate) struct Block<'a> {
    pub height: f32,
    pub draw: Draw<'a>,
}

impl<'a> Block<'a> {
    pub fn new(height: f32, draw: impl FnOnce(Frame, f32) -> Vec<El> + 'a) -> Self {
        Block {
            height,
            draw: Box::new(draw),
        }
    }
}

/// Blocks that belong together, on a tray of their own or straight on the page.
pub(crate) struct Group<'a> {
    pub tray: bool,
    pub gap: f32,
    pub blocks: Vec<Block<'a>>,
}

impl<'a> Group<'a> {
    pub fn tray(tall: bool) -> Self {
        Group {
            tray: true,
            gap: if tall { 14. } else { 9. },
            blocks: Vec::new(),
        }
    }

    pub fn open(gap: f32) -> Self {
        Group {
            tray: false,
            gap,
            blocks: Vec::new(),
        }
    }

    fn pad(&self) -> f32 {
        if self.tray { 16. } else { 0. }
    }

    fn height(&self) -> f32 {
        let gaps = self.gap * self.blocks.len().saturating_sub(1) as f32;
        self.blocks.iter().map(|b| b.height).sum::<f32>() + gaps + 2. * self.pad()
    }
}

/// Between a page's groups.
const GROUP_GAP: f32 = 16.;
/// From a tray's edge to what is on it.
pub(crate) const INSET: f32 = 24.;
/// A control's height: enough for a finger in a tall window.
pub(crate) const fn control_h(tall: bool) -> f32 {
    if tall { 60. } else { 50. }
}

/// A button of the row below a page: its key, its name, and what it does.
pub(crate) type Button<S> = (String, String, Rc<dyn Fn(&mut S)>);

/// What a page has besides Back.
pub(crate) struct Layout<'a, S> {
    pub groups: Vec<Group<'a>>,
    pub middle: Option<Button<S>>,
    /// Instead of Save.
    pub right: Option<Button<S>>,
}

/// The open settings page and the frame's two bars, to go over whatever is behind them.
pub(crate) fn view<H: Host>(s: &H, w: f32, h: f32) -> Vec<El> {
    let Some(settings) = s.settings() else {
        return Vec::new();
    };
    let players = s.players();
    let players = players.as_deref();
    let f = Frame::new(w, h, players);
    let mut page = page(s, settings, f);
    if let Some((key, text)) = notice(s, settings) {
        let mut block = line(f, &text, 20., key);
        // Room for the longest one: the page stays put while the focus moves along the rows.
        for note in row_notes(settings) {
            block.height = block.height.max(line(f, &note, 20., key).height);
        }
        match page.groups.last_mut() {
            Some(group) if group.tray && settings.page != Page::List => group.blocks.push(block),
            _ => {
                let mut group = Group::tray(f.tall);
                group.blocks.push(block);
                page.groups.push(group);
            }
        }
    }
    page.groups
        .push(actions(s, settings, f, page.middle, page.right));

    let total = page.groups.iter().map(Group::height).sum::<f32>()
        + GROUP_GAP * (page.groups.len() - 1) as f32;
    let (mut inner, mut y) = f.fit(total);
    if settings.page == Page::Overlay {
        // The sample figures need a corner of their own. Where the page leaves none beside
        // itself, it makes way for them, but only so far: a long list goes under it.
        let [width, height] = crate::overlay::size(&settings.overlay);
        if inner.left < width + 2. * ui::GAP {
            let clear = (height + ui::GAP).min(f.room() * f.u * 0.25) / f.u;
            let top = matches!(
                settings.overlay.corner,
                crate::overlay::Corner::TopLeft | crate::overlay::Corner::TopRight
            );
            let f = if top {
                f.clear(clear, 0.)
            } else {
                f.clear(0., clear)
            };
            (inner, y) = f.fit(total);
        }
    }
    let u = inner.u;
    let key = match settings.page {
        Page::List => "settings".to_owned(),
        page => format!("settings-{page:?}-{}", settings.rows_page),
    };
    let mut root = motion::page(el().size(w, h).absolute(0., 0.).key(key), u);
    for (n, group) in page.groups.into_iter().enumerate() {
        let (height, pad, gap) = (group.height(), group.pad(), group.gap);
        if group.tray {
            let rect = inner.rect(0., y, inner.width, height);
            let tray = ui::tray(el().key(format!("tray-{n}")), u);
            root = root.child(place(tray, rect).radius(frame::TILE_RADIUS * u));
        }
        let mut at = y + pad * u;
        for block in group.blocks {
            for e in (block.draw)(inner, at) {
                root = root.child(e);
            }
            at += (block.height + gap) * u;
        }
        y += (height + GROUP_GAP) * u;
    }
    let bars = frame::bars(
        s,
        f,
        (&title(settings), s.subtitle(), 0.),
        players,
        |s: &mut H, page, _| {
            with(move |t| {
                t.typing = None;
                t.capturing = None;
                t.rows_page = 0;
                t.page = page;
            })(s);
        },
    );
    let [top, bottom] = bars;
    let mut parts = Vec::new();
    if settings.page == Page::Overlay {
        // Between the bars, whose buttons it would cover.
        let (above, below) = (f.top * f.u, f.bottom * f.u);
        let area = [0., above, w, (h - above - below).max(0.)];
        parts.extend(crate::overlay::preview(&settings.overlay, area));
    }
    parts.extend([root, top, bottom]);
    parts
}

/// The one line under a page: what went wrong, what the session says, or what the focused
/// setting does.
fn notice<H: Host>(s: &H, settings: &Settings) -> Option<(&'static str, String)> {
    let loaded = settings
        .data
        .as_ref()
        .filter(|_| settings.page == Page::Controllers && !settings.changed())
        .and_then(|data| data.dsu.problems.first().cloned());
    if let Some(error) = settings
        .error
        .clone()
        .or_else(|| settings.edit_error())
        .or(loaded)
    {
        return Some(("settings-error", error));
    }
    if !s.status().is_empty() {
        return Some(("home-settings-status", s.status().to_owned()));
    }
    let text = match settings.page {
        Page::Controls => match &settings.saved_controls {
            Ok(_) => format!("Choose a card to pick what plays it. {}", s.applies()),
            Err(error) => error.clone(),
        },
        Page::Sounds => "Choose an option to hear it. Choices are kept as you make them.".into(),
        Page::Phone => return settings.phone_note().map(|note| ("phone-note", note)),
        _ if row_notes(settings).is_empty() => return None,
        _ => {
            let focused = s.focus().focused();
            let key = focused
                .as_deref()
                .and_then(|key| key.strip_prefix("setting-"));
            let rows = settings.rows();
            let row = rows.iter().find(|row| Some(row.key) == key);
            row.and_then(|row| row.note.clone()).unwrap_or_default()
        }
    };
    Some(("settings-note", text))
}

/// What the settings of a page of rows say about themselves.
fn row_notes(settings: &Settings) -> Vec<String> {
    let rows = match settings.page {
        Page::List | Page::Controls | Page::Sounds | Page::Phone => Vec::new(),
        _ => settings.rows(),
    };
    rows.into_iter().filter_map(|row| row.note).collect()
}

fn title(settings: &Settings) -> String {
    match settings.page {
        Page::List => "Settings".into(),
        Page::Display => "Display".into(),
        Page::Sound => "Sound".into(),
        Page::Sounds => "Menu sounds".into(),
        Page::Overlay => "Overlay".into(),
        Page::Controllers => settings.dsu_name().into(),
        Page::Phone => "Connect a phone".into(),
        Page::Controls => "Controllers".into(),
        Page::Remotes => "Wii Remotes".into(),
        Page::Keys => "Keyboard keys".into(),
        Page::Pad => "Gamepad buttons".into(),
        Page::Port(port) => port.name(),
        Page::Server(n) => format!("Server {}", n + 1),
        Page::Slot(n, slot) => format!("Server {} · slot {}", n + 1, slot + 1),
        Page::Disc => "Disc".into(),
    }
}

/// Text in the middle of a page's width, on as many lines as it takes.
pub(crate) fn line<'a>(f: Frame, text: &str, size: f32, key: &'static str) -> Block<'a> {
    let room = f.width - 2. * INSET;
    let lines = frame::lines(text, size, room);
    let step = size * 1.35;
    Block::new(lines.len() as f32 * step, move |f, y| {
        let rect = f.rect(INSET, y, room, lines.len() as f32 * step);
        let mut all = place(rune::col(), rect).key(key);
        for line in lines {
            all = all.child(
                el().size(rect[2], step * f.u)
                    .center()
                    .child(ink(line, size, f.u).max_w(rect[2]).truncate()),
            );
        }
        vec![all]
    })
}

/// A setting: its name, a small line under the name, and its control.
pub(crate) fn setting<'a>(
    f: Frame,
    name: &str,
    sub: &str,
    control: impl FnOnce(f32, [f32; 4]) -> Vec<El> + 'a,
) -> Block<'a> {
    let h = control_h(f.tall);
    let (name, sub) = (name.to_owned(), sub.to_owned());
    if f.tall {
        return Block::new(h + 28., move |f, y| {
            let u = f.u;
            let [x, _, w, _] = f.rect(INSET, y, f.width - 2. * INSET, h);
            let caption = row()
                .absolute(x + 4. * u, y)
                .size(w - 8. * u, 24. * u)
                .items_center()
                .gap(8. * u)
                .child(ink(name, 19., u))
                .child(muted(sub, 15., u).truncate());
            let mut parts = vec![caption];
            parts.extend(control(u, [x, y + 28. * u, w, h * u]));
            parts
        });
    }
    Block::new(h, move |f, y| {
        const CONTROL: f32 = 452.;
        let u = f.u;
        let room = (f.width - CONTROL - 2. * INSET - 20.) * u;
        let mut caption = rune::col()
            .absolute(f.rect(INSET + 4., y, 0., 0.)[0], y)
            .size(room, h * u)
            .justify_center()
            .child(ink(name, ui::NOTE + 1., u).max_w(room).truncate());
        if !sub.is_empty() {
            caption = caption.child(muted(sub, 14., u).max_w(room).truncate());
        }
        let mut parts = vec![caption];
        parts.extend(control(u, f.rect(f.width - INSET - CONTROL, y, CONTROL, h)));
        parts
    })
}

/// Buttons side by side, `columns` to a line, filling the width.
pub(crate) fn pills<'a, H: Host>(
    s: &'a H,
    f: Frame,
    inset: f32,
    columns: usize,
    list: Vec<Button<H>>,
) -> Vec<Block<'a>> {
    let h = control_h(f.tall) + 4.;
    let mut lines = Vec::new();
    let mut list = list.into_iter().peekable();
    while list.peek().is_some() {
        let line: Vec<_> = list.by_ref().take(columns).collect();
        lines.push(Block::new(h, move |f, y| {
            let gap = 12.;
            let n = line.len() as f32;
            let width = (f.width - 2. * inset - gap * (n - 1.)) / n;
            // One left over keeps the size of the others.
            let width = width.min(if f.tall { 480. } else { 560. });
            let left = (f.width - n * (width + gap) + gap) / 2.;
            line.into_iter()
                .enumerate()
                .map(|(i, (key, name, does))| {
                    let rect = f.rect(left + i as f32 * (width + gap), y, width, h);
                    frame::pill(s, rect, f.u, &key, &name, move |s: &mut H, _| does(s))
                })
                .collect()
        }));
    }
    lines
}

pub(crate) fn button<H: Host>(
    key: impl Into<String>,
    name: impl Into<String>,
    f: impl Fn(&mut H) + 'static,
) -> Button<H> {
    (key.into(), name.into(), Rc::new(f))
}

/// Back on the left, Save on the right, and a page's own button between them. They keep their
/// places on every page.
fn actions<'a, H: Host>(
    s: &'a H,
    settings: &'a Settings,
    f: Frame,
    middle: Option<Button<H>>,
    right: Option<Button<H>>,
) -> Group<'a> {
    let h = if f.tall { 60. } else { 58. };
    let list = settings.page == Page::List;
    let saves = !matches!(settings.page, Page::List | Page::Sounds | Page::Phone);
    let mut group = Group::open(0.);
    group.blocks.push(Block::new(h, move |f, y| {
        let u = f.u;
        let width = if f.tall { 164. } else { 242. };
        let mut parts = Vec::new();
        let left = if list { (f.width - 288.) / 2. } else { 0. };
        let back = f.rect(left, y, if list { 288. } else { width }, h);
        let save = f.rect(f.width - width, y, width, h);
        if let Some((key, name, does)) = middle {
            let across = f.width - 2. * (width + 12.);
            let wide = across.min(300.);
            let rect = f.rect((f.width - wide) / 2., y, wide, h);
            parts.push(frame::pill(s, rect, u, &key, &name, move |s: &mut H, _| {
                does(s)
            }));
        }
        if let Some((key, name, does)) = right {
            parts.push(frame::pill(s, save, u, &key, &name, move |s: &mut H, _| {
                does(s)
            }));
        } else if settings.changed() {
            parts.push(frame::pill(
                s,
                save,
                u,
                "settings-save",
                "Save",
                |s: &mut H, _| s.save_settings(),
            ));
        } else if saves {
            parts.push(frame::hollow(save, "Save", u));
        }
        parts.push(if list {
            frame::pill(s, back, u, "settings-menu", "Back", |s: &mut H, _| {
                s.close_settings()
            })
        } else {
            frame::pill(s, back, u, "settings-back", "Back", |s: &mut H, _| {
                s.settings_back()
            })
        });
        parts
    }));
    group
}

fn page<'a, H: Host>(s: &'a H, settings: &'a Settings, f: Frame) -> Layout<'a, H> {
    let mut out = Layout {
        groups: Vec::new(),
        middle: None,
        right: None,
    };
    match settings.page {
        Page::List => list_page(s, settings, f, &mut out),
        Page::Controls => controls_page(s, settings, f, &mut out),
        Page::Port(port) => port_page(s, settings, port, f, &mut out),
        Page::Controllers => {
            let mut group = Group::tray(f.tall);
            if settings.dsu.is_empty() {
                group.blocks.push(line(
                    f,
                    "Add a server that shares its controllers over the network.",
                    ui::NOTE,
                    "dsu-none",
                ));
            }
            let mut list: Vec<Button<H>> = settings
                .dsu
                .iter()
                .enumerate()
                .map(|(n, server)| {
                    let status = controllers::status_line(settings.status.get(n));
                    let name = format!("{}:{}  ·  {status}", server.host, server.port);
                    button(
                        format!("dsu-server-{n}"),
                        name,
                        with(move |t| t.page = Page::Server(n)),
                    )
                })
                .collect();
            if settings.dsu.len() < MAX_SERVERS {
                list.push(button(
                    "dsu-add",
                    "Add server",
                    with(|t| {
                        t.dsu.push(DsuServerConfig::default());
                        t.page = Page::Server(t.dsu.len() - 1);
                    }),
                ));
            }
            group.blocks.extend(pills(s, f, INSET, 1, list));
            out.groups.push(group);
        }
        Page::Server(n) => server_page(s, settings, n, f, &mut out),
        Page::Display
        | Page::Overlay
        | Page::Slot(..)
        | Page::Disc
        | Page::Remotes
        | Page::Keys
        | Page::Pad => rows_page(s, settings, f, &mut out),
        Page::Sound => {
            let locked = settings.running.map_or([false; 2], |run| run.sound_locked);
            let sub = |locked: bool| {
                if locked { "Chosen at start" } else { "" }
            };
            let mut group = Group::tray(f.tall);
            group
                .blocks
                .push(setting(f, "Volume", sub(locked[0]), move |u, rect| {
                    let value = format!("{:.0} %", settings.sound.volume * 100.);
                    let k = Knob {
                        key: "setting-volume",
                        name: "Volume",
                        value: &value,
                        size: ui::NOTE,
                        level: Some(settings.sound.volume),
                        locked: locked[0],
                        ..Knob::default()
                    };
                    knob(
                        s,
                        u,
                        &k,
                        rect,
                        Act::Step(Rc::new(|s: &mut H, up| with(move |t| t.step_volume(up))(s))),
                    )
                }));
            group
                .blocks
                .push(setting(f, "Sound", sub(locked[1]), move |u, rect| {
                    let k = Knob {
                        key: "setting-mute",
                        name: "Sound",
                        value: if settings.sound.mute { "Muted" } else { "On" },
                        size: ui::NOTE,
                        locked: locked[1],
                        ..Knob::default()
                    };
                    let flip = |s: &mut H, _: bool| with(|t| t.sound.mute = !t.sound.mute)(s);
                    knob(s, u, &k, rect, Act::Step(Rc::new(flip)))
                }));
            group.blocks.extend(pills(
                s,
                f,
                INSET,
                1,
                vec![button(
                    "settings-sounds",
                    "Menu sounds",
                    with(|t| {
                        t.page = Page::Sounds;
                        t.scrolled = 0.;
                    }),
                )],
            ));
            out.groups.push(group);
        }
        Page::Sounds => {
            let mut group = Group::tray(f.tall);
            // The list takes what the bars, the note and Back leave.
            let height = f.room() - 60. - GROUP_GAP - 32. - group.gap - 60.;
            group.blocks.push(Block::new(height, move |f, y| {
                vec![crate::sounds::view(s, f, y, height)]
            }));
            out.groups.push(group);
        }
        Page::Phone => crate::phone::page(s, settings, f, &mut out),
    }
    out
}

/// The settings by group, then how the menus look.
fn list_page<'a, H: Host>(s: &'a H, settings: &'a Settings, f: Frame, out: &mut Layout<'a, H>) {
    type Tile<H> = (Glyph, String, &'static str, Rc<dyn Fn(&mut H)>);
    let to = |page: Page| -> Rc<dyn Fn(&mut H)> { Rc::new(with(move |t| t.page = page)) };
    let mut rows: [Vec<Tile<H>>; 2] = [Vec::new(), Vec::new()];
    if let Some(data) = &settings.data {
        let offered = data.offered;
        // Without a game volume to set, straight to the menu's sounds.
        let sound = if offered.sound {
            Page::Sound
        } else {
            Page::Sounds
        };
        let hub = !settings.hub().is_empty();
        for (row, shown, icon, key, name, page) in [
            (
                0,
                offered.display,
                Glyph::Screen,
                "settings-display",
                "Display",
                Page::Display,
            ),
            (0, true, Glyph::Speaker, "settings-sound", "Sound", sound),
            (
                0,
                offered.overlay,
                Glyph::Stats,
                "settings-overlay",
                "Overlay",
                Page::Overlay,
            ),
            (
                0,
                offered.disc,
                Glyph::Disc,
                "settings-disc",
                "Disc",
                Page::Disc,
            ),
            (
                1,
                hub,
                Glyph::Pad,
                "settings-controls",
                "Controllers",
                Page::Controls,
            ),
            (
                1,
                offered.phone,
                Glyph::Phone,
                "settings-phone",
                "Connect a phone",
                Page::Phone,
            ),
        ] {
            if shown {
                rows[row].push((icon, key.to_owned(), name, to(page)));
            }
        }
    }
    if s.games_folders() {
        let open: Rc<dyn Fn(&mut H)> = Rc::new(|s: &mut H| s.open_games_folders());
        rows[1].push((
            Glyph::Drawer,
            "settings-folders".into(),
            "Games folders",
            open,
        ));
    }
    for (kind, icon) in [
        (Kind::Storage, Glyph::Drawer),
        (Kind::Downloads, Glyph::Camera),
    ] {
        if s.offers(kind) {
            let open: Rc<dyn Fn(&mut H)> = Rc::new(move |s: &mut H| s.open_panel(kind));
            rows[1].push((icon, format!("tool-{kind:?}"), kind.name(), open));
        }
    }
    let mut lines: Vec<Vec<Tile<H>>> = if f.tall {
        let mut all: Vec<_> = rows.into_iter().flatten().collect();
        let mut lines = Vec::new();
        while !all.is_empty() {
            let rest = all.split_off(all.len().min(2));
            lines.push(std::mem::replace(&mut all, rest));
        }
        lines
    } else {
        rows.into_iter().filter(|row| !row.is_empty()).collect()
    };
    // Lone tiles join the row before.
    if !f.tall && lines.len() == 2 && lines[1].len() == 1 && lines[0].len() < 4 {
        let last = lines.remove(1);
        lines[0].extend(last);
    }
    let mut group = Group::open(14.);
    let (h, size) = if f.tall {
        (92., [54., 20.])
    } else {
        (146., [74., 23.])
    };
    for line in lines {
        group.blocks.push(Block::new(h, move |f, y| {
            let n = line.len() as f32;
            let gap = 14.;
            let width = (f.width - gap * (n - 1.)) / n;
            line.into_iter()
                .enumerate()
                .map(|(i, (icon, key, name, open))| {
                    let rect = f.rect(i as f32 * (width + gap), y, width, h);
                    frame::tile(
                        s,
                        rect,
                        f.u,
                        icon,
                        size,
                        (&key, name, ""),
                        move |s: &mut H, _| open(s),
                    )
                })
                .collect()
        }));
    }
    if !group.blocks.is_empty() {
        out.groups.push(group);
    }
    let mut looks = Group::tray(f.tall);
    if f.tall {
        looks.blocks.push(Block::new(86., move |f, y| {
            let rect = f.rect(INSET, y + 28. * f.u, f.width - 2. * INSET, 58.);
            let mut parts = vec![look_caption("Appearance", None, rect, f.u)];
            parts.extend(appearance(s, rect, f.u));
            parts
        }));
        looks.blocks.push(Block::new(82., move |f, y| {
            let rect = f.rect(INSET, y + 28. * f.u, f.width - 2. * INSET, 54.);
            let name = theme::accent().name();
            let mut parts = vec![look_caption("Color", Some(name), rect, f.u)];
            parts.extend(swatches(s, rect, f.u));
            parts
        }));
    } else {
        looks.blocks.push(Block::new(78., move |f, y| {
            let half = (f.width - 3. * INSET) / 2.;
            let left = f.rect(INSET, y + 28. * f.u, half, 50.);
            let right = f.rect(2. * INSET + half, y + 28. * f.u, half, 50.);
            let name = theme::accent().name();
            let mut parts = vec![
                look_caption("Appearance", None, left, f.u),
                look_caption("Color", Some(name), right, f.u),
            ];
            parts.extend(appearance(s, left, f.u));
            parts.extend(swatches(s, right, f.u));
            parts
        }));
    }
    out.groups.push(looks);
}

/// The caption over a control at `rect`.
fn look_caption(name: &str, chosen: Option<&str>, [x, y, w, _]: [f32; 4], u: f32) -> El {
    let mut caption = row()
        .absolute(x + 4. * u, y - 29. * u)
        .size(w - 8. * u, 24. * u)
        .items_center()
        .gap(8. * u)
        .child(ink(name, 19., u));
    if let Some(chosen) = chosen {
        caption = caption.child(muted(chosen, ui::CAPTION, u));
    }
    caption
}

fn choose<H: Host>(s: &mut H, appearance: Appearance, accent: Accent) {
    cue::play(Cue::Step { up: true });
    if let Err(error) = theme::choose(appearance, accent) {
        s.note(error);
    }
}

/// Auto, Light and Dark in one sunk track; the one in use stands up in the accent's colour.
fn appearance<H: Host>(s: &H, rect: [f32; 4], u: f32) -> Vec<El> {
    let choices = Appearance::ALL.map(|appearance| {
        let key = match appearance {
            Appearance::Auto => "settings-appearance-auto",
            Appearance::Light => "settings-appearance-light",
            Appearance::Dark => "settings-appearance-dark",
        };
        (
            appearance,
            key,
            appearance.name(),
            theme::appearance() == appearance,
        )
    });
    frame::segments(s, rect, u, &choices, |s, choice| {
        choose(s, choice, theme::accent())
    })
}

/// The accents as round glossy buttons; the one in use has a tick and a rim.
fn swatches<H: Host>(s: &H, [x, y, w, h]: [f32; 4], u: f32) -> Vec<El> {
    let size = h - 6. * u;
    let step = (w - size) / (Accent::ALL.len() - 1) as f32;
    let mut parts = Vec::new();
    for (n, accent) in Accent::ALL.into_iter().enumerate() {
        let chosen = theme::accent() == accent;
        let rect = [x + n as f32 * step, y + 3. * u, size, size];
        if chosen {
            let out = 5. * u;
            parts.push(
                place(
                    el(),
                    [
                        rect[0] - out,
                        rect[1] - out,
                        size + 2. * out,
                        size + 2. * out,
                    ],
                )
                .radius(size / 2. + out)
                .border(2.5 * u, C::srgb(ui::palette().ink).alpha(0.75)),
            );
        }
        let mut face = ui::swatch(el(), accent, size, u).radius(size / 2.).center();
        if chosen {
            face = face.child(glyph::view(
                Glyph::Check,
                size * 0.5,
                C::WHITE,
                C::TRANSPARENT,
            ));
        }
        let name = format!(
            "Color: {}{}",
            accent.name(),
            if chosen { ", in use" } else { "" }
        );
        parts.push(
            frame::press(
                s,
                face,
                rect,
                size / 2.,
                u,
                (
                    &format!("settings-color-{}", accent.name().to_lowercase()),
                    &name,
                ),
                move |s: &mut H, _| choose(s, theme::appearance(), accent),
            )
            .help(accent.name()),
        );
    }
    parts
}

/// A page of rows of choices, with its pager.
fn rows_page<'a, H: Host>(s: &'a H, settings: &'a Settings, f: Frame, out: &mut Layout<'a, H>) {
    let rows = settings.rows();
    let pages = rows.len().div_ceil(ROWS_PER_PAGE).max(1);
    let mut group = Group::tray(f.tall);
    group.blocks.extend(
        rows.into_iter()
            .skip(settings.rows_page * ROWS_PER_PAGE)
            .take(ROWS_PER_PAGE)
            .map(|row| choice(s, settings, row, f)),
    );
    if pages > 1 {
        group.blocks.push(pager(
            s,
            settings.rows_page,
            pages,
            ["settings-page-prev", "settings-page-next"],
        ));
    }
    out.groups.push(group);
    if let Page::Slot(server, slot) = settings.page
        && !settings.changed()
        && let Some(row) = settings.dsu.get(server).and_then(|s| s.slots.get(slot))
        && row.enabled
        && row.target.kind == DsuTargetKind::WiiRemote
        && s.offers(Kind::Dsu(server, slot))
    {
        let kind = Kind::Dsu(server, slot);
        out.middle = Some(button(
            format!("tool-{kind:?}"),
            kind.name(),
            move |s: &mut H| s.open_panel(kind),
        ));
    }
}

/// One setting of choices: its name, and the value between arrows that step through them.
fn choice<'a, H: Host>(s: &'a H, settings: &Settings, row: Row, f: Frame) -> Block<'a> {
    // Seen without the focus on the row: "Smooth is used instead" (spec 04c section 5).
    let instead = row
        .note
        .as_deref()
        .filter(|_| row.key == "display_filter")
        .and_then(|note| Some(note.split_once(':')?.0.to_owned()));
    let sub = if let Some(instead) = &instead {
        instead
    } else if settings.running.is_none() || row.restart.is_empty() {
        ""
    } else if row.restart == "Next launch" {
        "Next launch"
    } else {
        "After a restart"
    };
    let keys = settings.page == Page::Keys;
    setting(f, row.label, sub, move |u, rect| {
        let key = row.key;
        let name = format!("setting-{key}");
        let k = Knob {
            key: &name,
            name: row.label,
            value: &row.selected_label,
            size: ui::NOTE,
            locked: row.locked,
            pending: row.pending,
            help: row.note.as_deref(),
            ..Knob::default()
        };
        let step = Rc::new(move |s: &mut H, on| with(move |t| t.cycle(key, on))(s));
        // Nothing to step through on the Keys page: a key row takes a key press instead.
        let act = if keys {
            Act::Turn(step)
        } else {
            Act::Step(step)
        };
        knob(s, u, &k, rect, act)
    })
}

/// "‹ 1 / 2 ›" under a page's rows.
fn pager<'a, H: Host>(s: &'a H, at: usize, pages: usize, keys: [&'static str; 2]) -> Block<'a> {
    Block::new(50., move |f, y| {
        let u = f.u;
        let middle = f.width / 2.;
        let mut parts = vec![
            place(el(), f.rect(middle - 60., y, 120., 50.))
                .center()
                .child(muted(format!("{} / {pages}", at + 1), ui::NOTE, u)),
        ];
        for (on, key) in [false, true].into_iter().zip(keys) {
            let x = middle + if on { 70. } else { -150. };
            let rect = f.rect(x, y, 80., 50.);
            let sign = if on { "›" } else { "‹" };
            if if on { at + 1 >= pages } else { at == 0 } {
                parts.push(frame::hollow(rect, sign, u));
                continue;
            }
            let face = ui::pill(sign, 80., 50., ui::LARGE, u).absolute(rect[0], rect[1]);
            let name = if on { "Next page" } else { "Previous page" };
            parts.push(target(
                s,
                face,
                key,
                rect,
                name,
                move |s: &mut H, _: &mut Tx| {
                    with(move |t| {
                        t.rows_page = if on {
                            t.rows_page + 1
                        } else {
                            t.rows_page.saturating_sub(1)
                        }
                    })(s)
                },
            ));
        }
        parts
    })
}

fn server_page<'a, H: Host>(
    s: &'a H,
    settings: &'a Settings,
    n: usize,
    f: Frame,
    out: &mut Layout<'a, H>,
) {
    let Some(server) = settings.dsu.get(n) else {
        return;
    };
    let mut group = Group::tray(f.tall);
    for (field, key, name, value) in [
        (Field::Host, "dsu-host", "Address", server.host.clone()),
        (Field::Port, "dsu-port", "Port", server.port.to_string()),
    ] {
        let typing = settings.typing == Some((n, field));
        group.blocks.push(setting(f, name, "", move |u, rect| {
            let k = Knob {
                key,
                name,
                value: &if typing { format!("{value}|") } else { value },
                size: ui::NOTE,
                pending: typing,
                ..Knob::default()
            };
            let start = move |s: &mut H, _: &mut Tx| with(move |t| t.typing = Some((n, field)))(s);
            knob(s, u, &k, rect, Act::Press(Rc::new(start)))
        }));
    }
    let slots = server
        .slots
        .iter()
        .enumerate()
        .take(4)
        .map(|(slot, entry)| {
            button(
                format!("dsu-slot-{slot}"),
                format!("Slot {}: {}", slot + 1, controllers::summary(entry)),
                with(move |t| {
                    t.typing = None;
                    t.page = Page::Slot(n, slot);
                }),
            )
        })
        .collect();
    group
        .blocks
        .extend(pills(s, f, INSET, if f.tall { 1 } else { 2 }, slots));
    out.groups.push(group);
    out.middle = Some(button(
        "dsu-remove",
        "Remove",
        with(move |t| {
            t.dsu.remove(n);
            t.typing = None;
            t.page = Page::Controllers;
        }),
    ));
}

/// A card per Wii Remote and GameCube port, over the ways to buttons, keys and devices.
fn controls_page<'a, H: Host>(s: &'a H, settings: &'a Settings, f: Frame, out: &mut Layout<'a, H>) {
    if settings.saved_controls.is_ok() {
        let resolved = port_view::resolve(
            &settings.controls,
            &settings.sources,
            &settings.dsu,
            &settings.status,
        );
        let ports: Vec<(Port, port_view::Card)> = Port::all()
            .map(|port| {
                let card = port_view::card(
                    port,
                    &settings.controls,
                    &settings.sources,
                    &settings.dsu,
                    &settings.status,
                    &resolved,
                );
                (port, card)
            })
            .collect();
        let gap = 14.;
        let (columns, h) = if f.tall { (2, 112.) } else { (4, 128.) };
        let mut group = Group::open(gap);
        for line in ports.chunks(columns) {
            let line = line.to_vec();
            group.blocks.push(Block::new(h, move |f, y| {
                let width = (f.width - gap * (columns - 1) as f32) / columns as f32;
                line.into_iter()
                    .enumerate()
                    .map(|(i, (port, card))| {
                        let rect = f.rect(i as f32 * (width + gap), y, width, h);
                        let pending = controls_page_pending(settings, port);
                        let accessories = card.accessories();
                        let face = port_card(
                            port,
                            &card,
                            accessories.as_deref(),
                            pending,
                            [width, h],
                            f.u,
                        );
                        let mut name = format!("{}: {}", card.title, card.source);
                        if let Some(extension) = &accessories {
                            name.push_str(", ");
                            name.push_str(extension);
                        }
                        frame::press(
                            s,
                            face,
                            rect,
                            ui::CARD_RADIUS * f.u,
                            f.u,
                            (&port_key(port), &name),
                            move |s: &mut H, _| {
                                with(move |t| {
                                    t.page = Page::Port(port);
                                    t.rows_page = 0;
                                })(s)
                            },
                        )
                    })
                    .collect()
            }));
        }
        out.groups.push(group);
    }
    let mut list: Vec<Button<H>> = settings
        .hub()
        .into_iter()
        .map(|(key, name, page)| {
            button(
                key,
                name,
                with(move |t| {
                    t.page = page;
                    t.rows_page = 0;
                }),
            )
        })
        .collect();
    // HOME has the phone page on its own pages already.
    if settings.phones() && settings.running.is_none() {
        list.push(button(
            "controls-phone",
            "Connect a phone",
            with(|t| {
                t.phone.up = Page::Controls;
                t.page = Page::Phone;
            }),
        ));
    }
    for kind in [Kind::Phones, Kind::Pads] {
        if s.offers(kind) {
            list.push(button(
                format!("tool-{kind:?}"),
                kind.name(),
                move |s: &mut H| s.open_panel(kind),
            ));
        }
    }
    let columns = match (f.tall, list.len()) {
        (true, _) => 2,
        (false, 5..=6) => 3,
        _ => 4,
    };
    let mut group = Group::open(12.);
    group.blocks.extend(pills(s, f, 0., columns, list));
    if !group.blocks.is_empty() {
        out.groups.push(group);
    }
}

/// One port's card: what plays it, how it is doing, and a Remote's extension. An empty port
/// is quieter; an unsaved change is tinted.
fn port_card(
    port: Port,
    card: &port_view::Card,
    accessories: Option<&str>,
    pending: bool,
    [w, h]: [f32; 2],
    u: f32,
) -> El {
    let p = ui::palette();
    let face = if pending {
        ui::raised(el(), p.pending, u)
    } else if card.connected {
        ui::raised(el(), p.face, u)
    } else {
        el().fill(C::srgb(p.base).alpha(0.82))
    };
    let color = C::srgb(if card.connected { p.ink } else { p.muted });
    let dot = C::srgb(if card.connected { p.accent } else { p.frame });
    let text = 64.;
    let room = (w - text - 8.) * u;
    let lines = 3 + usize::from(accessories.is_some());
    let top = (h - lines as f32 * 24.) / 2.;
    let mut e = face
        .radius(ui::CARD_RADIUS * u)
        .border(ui::RIM * u, ui::rim())
        .child(
            glyph::view(frame::device(port, card), 44. * u, color, C::srgb(p.face))
                .absolute(12. * u, (h - 44.) / 2. * u),
        )
        .child(
            muted(&card.title, 16., u)
                .absolute(text * u, (top + 1.) * u)
                .max_w(room)
                .truncate(),
        )
        .child(
            label(
                card.source.strip_prefix("Auto · ").unwrap_or(&card.source),
                20. * u,
            )
            .color(color)
            .absolute(text * u, (top + 23.) * u)
            .max_w(room)
            .truncate(),
        )
        .child(
            el().size(10. * u, 10. * u)
                .radius(5. * u)
                .fill(dot)
                .absolute(text * u, (top + 55.) * u),
        )
        .child(
            // That the keyboard plays along is on the port's own page.
            muted(card.status.replace(" + keys", ""), 16., u)
                .absolute((text + 17.) * u, (top + 50.) * u)
                .max_w(room - 17. * u)
                .truncate(),
        );
    if let Some(extension) = accessories {
        e = e.child(
            muted(extension, ui::fitting(extension, 16., room / u), u)
                .absolute(text * u, (top + 73.) * u)
                .max_w(room)
                .truncate(),
        );
    }
    e
}

/// What plays one port: its source, and a Remote's extension.
fn port_page<'a, H: Host>(
    s: &'a H,
    settings: &'a Settings,
    port: Port,
    f: Frame,
    out: &mut Layout<'a, H>,
) {
    let list = port_view::choices(
        port,
        &settings.controls,
        &settings.sources,
        &settings.dsu,
        &settings.status,
    );
    let chosen = settings.controls.ports.source(port).clone();
    let pages = list.len().div_ceil(CHOICES_PER_PAGE).max(1);
    let at = settings.rows_page.min(pages - 1);
    let first = at * CHOICES_PER_PAGE;
    let columns = if f.tall { 1 } else { 2 };
    let shown: Vec<(usize, port_view::Choice)> = list
        .into_iter()
        .enumerate()
        .skip(first)
        .take(CHOICES_PER_PAGE)
        .collect();
    let mut group = Group::tray(f.tall);
    group.gap = 10.;
    for line in shown.chunks(columns) {
        let line = line.to_vec();
        let chosen = chosen.clone();
        group.blocks.push(Block::new(62., move |f, y| {
            let gap = 14.;
            let width = (f.width - 2. * INSET - gap * (columns - 1) as f32) / columns as f32;
            line.into_iter()
                .enumerate()
                .map(|(i, (n, choice))| {
                    let rect = f.rect(INSET + i as f32 * (width + gap), y, width, 62.);
                    let face = source(&choice, choice.source == chosen, width, f.u);
                    let source = choice.source;
                    frame::press(
                        s,
                        face,
                        rect,
                        rect[3] / 2.,
                        f.u,
                        (
                            &format!("port-source-{n}"),
                            &format!("{}: {}", choice.name, choice.status),
                        ),
                        move |s: &mut H, _| {
                            let source = source.clone();
                            with(move |t| t.pick(port, source.clone()))(s)
                        },
                    )
                })
                .collect()
        }));
    }
    if pages > 1 {
        let keys = ["port-page-prev", "port-page-next"];
        group.blocks.push(pager(s, at, pages, keys));
    }
    let resolved = port_view::resolve(
        &settings.controls,
        &settings.sources,
        &settings.dsu,
        &settings.status,
    );
    let can_use_own = port_view::can_use_own_accessory(port, &settings.sources, &resolved);
    let own = can_use_own && settings.controls.ports.own_accessory[port.index];
    if can_use_own {
        group.blocks.push(setting(
            f,
            "Use this Remote's own accessories",
            "",
            move |u, rect| {
                let k = Knob {
                    key: "port-own-accessory",
                    name: "Use this Remote's own accessories",
                    value: if own { "On" } else { "Off" },
                    size: ui::NOTE,
                    ..Knob::default()
                };
                let step = move |s: &mut H, _: bool| {
                    with(move |t| t.controls.ports.own_accessory[port.index] = !own)(s)
                };
                knob(s, u, &k, rect, Act::Step(Rc::new(step)))
            },
        ));
    }
    if port.kind == PortKind::Remote && !own {
        group
            .blocks
            .push(setting(f, "Extension", "", move |u, rect| {
                let shown = port_view::extension_label(port, &settings.controls, &settings.dsu);
                let k = Knob {
                    key: "port-extension",
                    name: "Extension",
                    value: &shown,
                    size: ui::NOTE,
                    ..Knob::default()
                };
                let step = move |s: &mut H, on: bool| {
                    with(move |t| port_view::step_extension(port, &mut t.controls, &mut t.dsu, on))(
                        s,
                    )
                };
                knob(s, u, &k, rect, Act::Step(Rc::new(step)))
            }));
        #[cfg(not(target_family = "wasm"))]
        {
            let locked = settings.sources.motion_plus_override[port.index];
            let on = locked || settings.controls.ports.motion_plus[port.index];
            let note = if locked {
                "Locked by the command line"
            } else if settings.running.is_some() {
                "Next launch"
            } else {
                ""
            };
            group
                .blocks
                .push(setting(f, "MotionPlus", note, move |u, rect| {
                    let k = Knob {
                        key: "port-motion-plus",
                        name: "MotionPlus",
                        value: if on { "On" } else { "Off" },
                        size: ui::NOTE,
                        locked,
                        ..Knob::default()
                    };
                    let step = move |s: &mut H, _: bool| {
                        with(move |t| t.controls.ports.motion_plus[port.index] = !on)(s)
                    };
                    knob(s, u, &k, rect, Act::Step(Rc::new(step)))
                }));
        }
    }
    out.groups.push(group);
    // Where the chosen source is set up: its buttons, keys, DSU slot or Remotes.
    let setup = match &chosen {
        Source::Gamepad { .. } => Some(("Buttons", Page::Pad)),
        Source::Keyboard => Some(("Keys", Page::Keys)),
        Source::Dsu { server, .. }
            if settings
                .dsu
                .get(usize::from(*server))
                .is_some_and(|server| server.phone.is_some()) =>
        {
            Some(("Phone", Page::Phone))
        }
        Source::Dsu { server, slot } if settings.dsu.len() > usize::from(*server) => Some((
            "DSU slot",
            Page::Slot(usize::from(*server), usize::from(*slot)),
        )),
        Source::RealRemote(_) | Source::Auto if port.kind == PortKind::Remote => {
            Some(("Remote options", Page::Remotes))
        }
        _ => None,
    };
    if let Some((name, page)) = setup
        && (!page.controls() || settings.saved_controls.is_ok())
    {
        out.middle = Some(button(
            "port-setup",
            name,
            with(move |t| {
                t.phone.up = t.page;
                t.page = page;
                t.rows_page = 0;
            }),
        ));
    }
}

/// One source in a port's picker; the one in use has a tick.
fn source(choice: &port_view::Choice, chosen: bool, width: f32, u: f32) -> El {
    let p = ui::palette();
    let icon = match choice.tag {
        "AUTO" => Glyph::Channels,
        "OFF" => Glyph::Cross,
        "KEYS" => Glyph::Keyboard,
        "PHONE" => Glyph::Phone,
        "WII" => Glyph::Remote,
        _ => Glyph::Pad,
    };
    let fill = if chosen { p.pending } else { p.face };
    let color = C::srgb(if choice.connected { p.ink } else { p.muted });
    let mut face = ui::raised(el(), fill, u)
        .radius(31. * u)
        .border(ui::RIM * u, ui::rim())
        .child(glyph::view(icon, 36. * u, color, C::srgb(fill)).absolute(24. * u, 13. * u))
        .child(
            label(
                &choice.name,
                ui::fitting(&choice.name, ui::NOTE, width - 132.) * u,
            )
            .color(color)
            .absolute(76. * u, 7. * u)
            .max_w((width - 132.) * u)
            .truncate(),
        )
        .child(
            muted(&choice.status, 16., u)
                .absolute(76. * u, 34. * u)
                .max_w((width - 132.) * u)
                .truncate(),
        );
    if chosen {
        face = face.child(
            glyph::view(Glyph::Check, 26. * u, C::srgb(p.accent), C::TRANSPARENT)
                .absolute((width - 48.) * u, 18. * u),
        );
    }
    face
}
