//! Small, platform-independent HOME and Options pages. Platforms advertise only the
//! pages they can fill, and answer actions while a page is open.
use crate::cue::{self, Cue};
use crate::frame;
use crate::host::Navigate;
use crate::tokens::{self as ui, motion};
use rune::{Color as C, El, Pixels, Tx, el};
use serde::{Deserialize, Serialize};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Phones,
    Pads,
    Motion,
    Storage,
    Downloads,
    Log,
    /// A game could not start or go on.
    Notice,
    Dsu(usize, usize),
    /// The disc in the Wii Menu's drive.
    Disc,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Phones => "Connect a phone",
            Self::Pads => "Set up a gamepad",
            Self::Motion => "Nunchuk and swing",
            Self::Storage => "Saves and settings",
            Self::Downloads => "Captures",
            Self::Log => "Build log",
            Self::Notice => "There was a problem",
            Self::Dsu(..) => "Set up controller",
            Self::Disc => "Disc",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    Phones {
        available: bool,
        url: String,
        peers: Vec<String>,
    },
    Pads {
        devices: Vec<Pad>,
        prompt: String,
        message: String,
    },
    Motion {
        extensions: [Option<bool>; 4],
        strength: u8,
    },
    Storage {
        persistent: bool,
        restart: bool,
    },
    Downloads {
        recording: bool,
        report: bool,
        capture: bool,
    },
    Log(Vec<String>),
    Notice {
        text: String,
        details: Vec<String>,
        /// The details show.
        open: bool,
        /// Offers to start the game again.
        again: bool,
    },
    Dsu {
        touch: Option<[u16; 2]>,
    },
    Disc(Discs),
    Error(String),
}

impl Content {
    /// The lines on the page's sunk field, if it shows one.
    fn log(&self) -> Option<&[String]> {
        match self {
            Self::Log(lines)
            | Self::Notice {
                details: lines,
                open: true,
                ..
            } => Some(lines),
            _ => None,
        }
    }
}

/// What can be in the Wii Menu's drive, by name, and which of them is chosen.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Discs {
    pub names: Vec<String>,
    pub chosen: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pad {
    pub slot: u32,
    pub name: String,
    pub learned: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Back,
    Learn(u32),
    Forget(u32),
    Skip,
    Cancel,
    Extension(usize, bool),
    Swing(u8),
    Export,
    Import,
    Recording,
    Report,
    Capture,
    Details,
    Again,
    Scroll(bool),
    /// The log by this many lines, earlier when positive.
    Lines(i32),
    MotionSign,
    Corner([u16; 2]),
    Bounds([u16; 2], [u16; 2]),
    /// Put this one of [`Discs`] in the drive.
    Insert(usize),
}

pub(crate) struct Panel {
    pub kind: Kind,
    pub content: Content,
    pub message: String,
    pub selected: usize,
    qr: Option<Pixels>,
    offset: usize,
    first: Option<[u16; 2]>,
    confirm: bool,
}

const LINES: usize = 13;
/// The discs on one page.
const DISCS: usize = 8;

/// A tool page's measures in units: its margin, a line of text for each of its size, from one
/// row of buttons to the next, the phone code's side and the height of what is beside it.
const PAD: f32 = 40.;
const LEADING: f32 = 1.35;
const STEP: f32 = ui::PILL_H + 14.;
const QR: f32 = 330.;
const PHONE_NOTES: f32 = 290.;

/// What a tool page is made of.
enum Part {
    /// Centred, on as many lines as it takes.
    Text(String, f32),
    Gap(f32),
    Log,
    Phones,
    /// These of the page's buttons, in rows.
    Buttons(Range<usize>),
}

impl Panel {
    pub fn new(kind: Kind, result: Result<Content, String>) -> Self {
        let mut panel = Self {
            kind,
            content: Content::Error(String::new()),
            message: String::new(),
            selected: 0,
            qr: None,
            offset: 0,
            first: None,
            confirm: false,
        };
        panel.update(result);
        panel
    }

    pub fn update(&mut self, result: Result<Content, String>) -> bool {
        let content = result.unwrap_or_else(Content::Error);
        if self.content == content {
            return false;
        }
        if let Content::Phones { url, .. } = &content
            && !matches!(&self.content,Content::Phones{url:old,..} if old==url)
        {
            self.qr = qr_pixels(url);
        }
        if let Some(lines) = content.log() {
            self.offset = self.offset.min(lines.len().saturating_sub(LINES));
        }
        self.content = content;
        self.selected = self.selected.min(self.buttons().len() - 1);
        true
    }

    /// Puts the focus on the page's last button.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn select_last(&mut self) {
        self.selected = self.buttons().len() - 1;
    }

    pub fn learning(&self) -> bool {
        matches!(&self.content, Content::Pads{prompt,..} if !prompt.is_empty())
    }

    /// Keep local steps (scroll, first corner, import confirmation) out of the host.
    pub fn resolve(&mut self, action: Action) -> Option<Action> {
        self.message.clear();
        match action {
            Action::Scroll(earlier) if let Content::Disc(discs) = &self.content => {
                let next = if earlier {
                    self.offset.checked_sub(DISCS)
                } else {
                    Some(self.offset + DISCS).filter(|&next| next < discs.names.len())
                };
                self.offset = next.unwrap_or(self.offset);
                self.selected = self.selected.min(self.buttons().len() - 1);
                None
            }
            Action::Scroll(older) => {
                let lines = self.content.log()?;
                self.offset = if older {
                    (self.offset + LINES).min(lines.len().saturating_sub(LINES))
                } else {
                    self.offset.saturating_sub(LINES)
                };
                None
            }
            Action::Lines(lines) => {
                if let Some(log) = self.content.log() {
                    self.offset = self
                        .offset
                        .saturating_add_signed(lines as isize)
                        .min(log.len().saturating_sub(LINES));
                }
                None
            }
            Action::Details => {
                if let Content::Notice { open, details, .. } = &mut self.content {
                    *open = !*open;
                    self.offset = details.len().saturating_sub(LINES);
                }
                None
            }
            Action::Back if self.confirm => {
                cue::play(Cue::Back);
                self.confirm = false;
                self.selected = 0;
                None
            }
            Action::Import if !self.confirm => {
                cue::play(Cue::Dialog);
                self.confirm = true;
                self.selected = 1;
                None
            }
            Action::Corner(point) => match self.first.take() {
                None => {
                    self.first = Some(point);
                    None
                }
                Some(first) => Some(Action::Bounds(first, point)),
            },
            Action::Back if self.learning() => Some(Action::Cancel),
            other => {
                self.confirm = false;
                Some(other)
            }
        }
    }

    pub fn navigate(&mut self, step: Navigate) -> Option<Action> {
        let list = self.buttons();
        match step {
            Navigate::Select => return Some(list[self.selected.min(list.len() - 1)].1),
            Navigate::Back => return Some(Action::Back),
            Navigate::Menu => {}
            Navigate::PageLeft => return Some(Action::Scroll(true)),
            Navigate::PageRight => return Some(Action::Scroll(false)),
            Navigate::Left | Navigate::Up => {
                self.selected = self.selected.checked_sub(1).unwrap_or(list.len() - 1);
                cue::play(Cue::Hover);
            }
            Navigate::Right | Navigate::Down => {
                self.selected = (self.selected + 1) % list.len();
                cue::play(Cue::Hover);
            }
        }
        None
    }

    fn buttons(&self) -> Vec<(String, Action)> {
        let mut buttons = Vec::new();
        match &self.content {
            Content::Storage { .. } if self.confirm => {
                buttons.push(("Replace from file".into(), Action::Import))
            }
            Content::Storage { .. } => buttons.extend([
                ("Export to file".into(), Action::Export),
                ("Import from file".into(), Action::Import),
            ]),
            Content::Downloads {
                recording,
                report,
                capture,
            } => {
                for (available, name, action) in [
                    (*recording, "Save input recording", Action::Recording),
                    (*report, "Save run report", Action::Report),
                    (*capture, "Download capture", Action::Capture),
                ] {
                    if available {
                        buttons.push((name.to_owned(), action));
                    }
                }
            }
            Content::Motion {
                extensions,
                strength,
            } => {
                for (i, &on) in extensions.iter().enumerate() {
                    if let Some(on) = on {
                        buttons.push((
                            format!("Remote {}   ·   {}", i + 1, if on { "On" } else { "Off" }),
                            Action::Extension(i, !on),
                        ));
                    }
                }
                buttons.extend([
                    (
                        "−   Weaker".into(),
                        Action::Swing(strength.saturating_sub(1).max(5)),
                    ),
                    ("+   Stronger".into(), Action::Swing((strength + 1).min(20))),
                ]);
            }
            Content::Pads { devices, .. } => {
                if self.learning() {
                    buttons.push(("Skip".into(), Action::Skip));
                } else {
                    for (n, pad) in devices.iter().take(4).enumerate() {
                        buttons.push((
                            format!("{}   ·   {}", n + 1, pad.name),
                            Action::Learn(pad.slot),
                        ));
                        if pad.learned {
                            buttons
                                .push((format!("Forget pad {}", n + 1), Action::Forget(pad.slot)));
                        }
                    }
                }
            }
            Content::Disc(discs) => {
                let page = discs.names.iter().enumerate().skip(self.offset).take(DISCS);
                for (n, name) in page {
                    let mark = if n == discs.chosen { "✓   " } else { "" };
                    buttons.push((format!("{mark}{name}"), Action::Insert(n)));
                }
                if discs.names.len() > DISCS {
                    buttons.extend([
                        ("▲   Earlier".into(), Action::Scroll(true)),
                        ("▼   Later".into(), Action::Scroll(false)),
                    ]);
                }
            }
            Content::Notice { details, open, .. } if !details.is_empty() => {
                let name = if *open { "Hide details" } else { "Details" };
                buttons.push((name.into(), Action::Details));
            }
            _ => {}
        }
        match &self.content {
            content if content.log().is_some_and(|lines| lines.len() > LINES) => buttons.extend([
                ("▲   Earlier".into(), Action::Scroll(true)),
                ("▼   Later".into(), Action::Scroll(false)),
            ]),
            Content::Dsu { touch } => {
                buttons.push(("Set level".into(), Action::MotionSign));
                if let Some(point) = touch {
                    buttons.push((
                        if self.first.is_some() {
                            "Set second corner"
                        } else {
                            "Set first corner"
                        }
                        .into(),
                        Action::Corner(*point),
                    ));
                }
            }
            _ => {}
        }
        if matches!(self.content, Content::Notice { again: true, .. }) {
            buttons.push(("Try again".into(), Action::Again));
        }
        buttons.push((
            if self.learning() || self.confirm {
                "Cancel"
            } else if self.kind == Kind::Notice {
                "OK"
            } else {
                "Back"
            }
            .into(),
            Action::Back,
        ));
        buttons
    }

    /// What the page says and offers over Back, from top to bottom.
    fn parts(&self, status: &str) -> Vec<Part> {
        let text = |text: &str, size| Part::Text(text.to_owned(), size);
        let buttons = self.buttons();
        let all = buttons.len() - 1;
        let mut parts = Vec::new();
        match &self.content {
            Content::Phones {
                available: false, ..
            } => parts.extend([
                text("Use your phone as a Wii Remote", ui::DATE),
                Part::Gap(14.),
                text(
                    "Start a Wii game, then press HOME. Under Controllers, choose Connect a \
                     phone and scan the code.",
                    ui::BODY,
                ),
                Part::Gap(20.),
            ]),
            Content::Phones { .. } => parts.push(Part::Phones),
            Content::Pads {
                devices, prompt, ..
            } => {
                if self.learning() {
                    parts.extend([
                        text("On your gamepad", ui::BODY),
                        Part::Gap(10.),
                        text(prompt, ui::TITLE),
                        Part::Gap(10.),
                        text("Let go before the next step.", ui::NOTE),
                        Part::Gap(24.),
                    ]);
                } else {
                    parts.extend([
                        text(
                            if devices.is_empty() {
                                "Connect a gamepad to get started."
                            } else {
                                "Choose a gamepad to set up its buttons and sticks."
                            },
                            ui::BODY,
                        ),
                        Part::Gap(20.),
                    ]);
                }
                parts.push(Part::Buttons(0..all));
            }
            Content::Motion { strength, .. } => {
                parts.extend([
                    text("Nunchuk", ui::LARGE),
                    Part::Gap(12.),
                    Part::Buttons(0..all - 2),
                    Part::Gap(20.),
                    text(
                        &format!("Swing strength   ·   {:.1}×", f32::from(*strength) / 10.),
                        ui::LARGE,
                    ),
                    Part::Gap(12.),
                    Part::Buttons(all - 2..all),
                ]);
            }
            Content::Storage {
                persistent,
                restart,
            } => {
                let (heading, info) = if self.confirm {
                    (
                        "Import saves and settings?",
                        if *restart {
                            "This replaces this game’s data and restarts the game."
                        } else {
                            "Matching saves and settings will be replaced for the whole library."
                        },
                    )
                } else {
                    (
                        if *persistent {
                            "Saves and settings on this device"
                        } else {
                            "Your browser may clear its storage"
                        },
                        if *restart {
                            "Export this game’s saves and settings before importing."
                        } else {
                            "Back up saves and settings for the whole library."
                        },
                    )
                };
                parts.extend([
                    text(heading, ui::DATE),
                    Part::Gap(12.),
                    text(info, ui::BODY),
                    Part::Gap(28.),
                    Part::Buttons(0..all),
                ]);
            }
            Content::Downloads { .. } => parts.extend([
                text("Save files from this session", ui::BODY),
                Part::Gap(20.),
                Part::Buttons(0..all),
            ]),
            Content::Log(_) => parts.extend([Part::Log, Part::Gap(16.), Part::Buttons(0..all)]),
            Content::Notice {
                text: what, open, ..
            } => {
                parts.extend([Part::Gap(14.), text(what, ui::BODY), Part::Gap(24.)]);
                if *open {
                    parts.extend([Part::Log, Part::Gap(16.)]);
                }
                parts.push(Part::Buttons(0..all));
            }
            Content::Dsu { touch } => parts.extend([
                text(
                    "Rest the controller flat and face up, then press Set level.",
                    ui::BODY,
                ),
                Part::Gap(12.),
                text(
                    if self.first.is_some() {
                        "Touch the opposite corner of its touchpad, then set the second corner."
                    } else {
                        "Touch one corner of its touchpad, then set the first corner."
                    },
                    ui::BODY,
                ),
                Part::Gap(20.),
                text(
                    if touch.is_some() {
                        "Touch found"
                    } else {
                        "Waiting for a touch…"
                    },
                    ui::LARGE,
                ),
                Part::Gap(24.),
                Part::Buttons(0..all),
            ]),
            Content::Disc(_) => parts.extend([
                text(
                    "The game in the drive. The Wii Menu starts again when you change it.",
                    ui::BODY,
                ),
                Part::Gap(20.),
                Part::Buttons(0..all),
            ]),
            Content::Error(error) => {
                parts.extend([Part::Gap(30.), text(error, ui::BODY), Part::Gap(30.)])
            }
        }
        // News stands over Back, in a place of its own so that nothing moves when it comes.
        let news = match &self.content {
            _ if !self.message.is_empty() => &self.message,
            Content::Pads { message, .. } if !message.is_empty() => message,
            _ => status,
        };
        parts.extend([
            Part::Gap(10.),
            if news.is_empty() {
                Part::Gap(ui::NOTE * LEADING)
            } else {
                text(news, ui::NOTE)
            },
            Part::Gap(10.),
            Part::Buttons(all..all + 1),
        ]);
        parts
    }

    pub fn view<S: 'static>(
        &self,
        w: f32,
        h: f32,
        status: &str,
        act: fn(&mut S, Action, &mut Tx),
    ) -> El {
        let p = ui::palette();
        let tall = ui::tall(w, h);
        let width = if tall { 520. } else { 860. };
        let room = width - 2. * PAD;
        let buttons = self.buttons();
        let parts = self.parts(status);
        let columns = |range: &Range<usize>| {
            let widest = range.clone().map(|i| buttons[i].0.chars().count()).max();
            // Long names need a tall window's whole width.
            if self.kind == Kind::Downloads || tall && widest.unwrap_or(0) > 14 {
                1
            } else {
                2.min(range.len().max(1))
            }
        };
        let height = |part: &Part| match part {
            Part::Text(text, size) => frame::lines(text, *size, room).len() as f32 * size * LEADING,
            Part::Gap(gap) => *gap,
            Part::Log => LINES as f32 * 28. + 24.,
            Part::Phones if tall => QR + 14. + PHONE_NOTES,
            Part::Phones => QR.max(PHONE_NOTES),
            Part::Buttons(range) => {
                (range.len().div_ceil(columns(range)) as f32 * STEP - (STEP - ui::PILL_H)).max(0.)
            }
        };
        const HEAD: f32 = 28. + ui::TITLE * LEADING + 22.;
        let total = HEAD + parts.iter().map(height).sum::<f32>() + 30.;
        // A long page is drawn a little smaller instead of leaving the window.
        let u = if tall {
            (w / 560.).min(h / 1000.)
        } else {
            ui::unit(w, h, 960.)
        }
        .min(h / (total + 40.));
        let left = (w - width * u) / 2.;
        let top = (h - total * u) / 2.;
        let mut card = ui::raised(el(), p.face, u)
            .key(format!("panel-{:?}", self.kind))
            .absolute(left, top)
            .size(width * u, total * u)
            .radius(frame::TILE_RADIUS * u)
            .border(ui::RIM * u, ui::rim())
            .child(ui::centered(
                self.kind.name(),
                ui::TITLE,
                width * u,
                28. * u,
                u,
            ));
        let mut y = HEAD;
        for part in parts {
            let part_h = height(&part);
            match part {
                Part::Gap(_) => {}
                Part::Text(text, size) => {
                    let lines = frame::lines(&text, size, room);
                    card = card.child(frame::centered(&lines, size, width * u, y * u, u));
                }
                Part::Log => card = card.child(self.log(room, y, part_h, u)),
                Part::Phones => card = card.children(self.phones(width, y, tall, u)),
                Part::Buttons(range) => {
                    let columns = columns(&range);
                    let count = range.len();
                    for (n, i) in range.enumerate() {
                        let (name, action) = &buttons[i];
                        let (row, at) = (n / columns, n % columns);
                        let here = columns.min(count - row * columns) as f32;
                        let widest = if i + 1 == buttons.len() {
                            ui::PILL_W
                        } else {
                            400.
                        };
                        let each =
                            ((room - 14. * (columns - 1) as f32) / columns as f32).min(widest);
                        let x = width / 2. + (at as f32 - here / 2.) * (each + 14.) + 7.;
                        let spot = [x, y + row as f32 * STEP];
                        card = card.child(self.button(i, name, *action, spot, each, u, act));
                    }
                }
            }
            y += part_h;
        }
        let card = motion::dialog(card);
        let layer = crate::wheel::lines(
            el().key("tool-layer")
                .w_full()
                .h_full()
                .absolute(0., 0.)
                .fill(C::srgb(p.bar_base).alpha(ui::DIM))
                .cursor(crate::art::NORMAL)
                .hit()
                .child(card),
            move |s: &mut S, lines, tx| act(s, Action::Lines(lines), tx),
        );
        motion::overlay(layer)
    }

    #[allow(clippy::too_many_arguments)]
    fn button<S: 'static>(
        &self,
        index: usize,
        name: &str,
        action: Action,
        [x, y]: [f32; 2],
        width: f32,
        u: f32,
        act: fn(&mut S, Action, &mut Tx),
    ) -> El {
        let mut pill = ui::pill(name, width, ui::PILL_H, ui::ACTION, u)
            .absolute(x * u, y * u)
            .key(format!("panel-{action:?}"));
        if self.selected == index {
            pill = pill.child(ui::ring(
                [0., 0., width * u, ui::PILL_H * u],
                ui::PILL_H * u / 2.,
                u,
            ));
        }
        crate::menu::control_tx(pill, name, move |s: &mut S, tx: &mut Tx| act(s, action, tx))
    }

    /// The last lines of the log, on a sunk field.
    fn log(&self, room: f32, y: f32, height: f32, u: f32) -> El {
        let Some(lines) = self.content.log() else {
            return el();
        };
        let mut field = ui::sunk(el(), ui::palette().field, u)
            .absolute(PAD * u, y * u)
            .size(room * u, height * u)
            .radius(ui::CARD_RADIUS * u)
            .border(ui::RIM * u, ui::rim());
        if lines.is_empty() {
            return field
                .center()
                .child(frame::muted("Nothing yet.", ui::NOTE, u));
        }
        let end = lines.len().saturating_sub(self.offset);
        for (i, text) in lines[end.saturating_sub(LINES)..end].iter().enumerate() {
            field = field.child(
                frame::ink(text, 19., u)
                    .absolute(20. * u, (12. + i as f32 * 28.) * u)
                    .max_w((room - 40.) * u)
                    .truncate(),
            );
        }
        field
    }

    /// The code to scan and who has joined: side by side, or stacked in a tall window.
    fn phones(&self, width: f32, y: f32, tall: bool, u: f32) -> Vec<El> {
        let Content::Phones { url, peers, .. } = &self.content else {
            return Vec::new();
        };
        let mut parts = Vec::new();
        let (qr, notes, room) = if tall {
            (
                [(width - QR) / 2., y],
                [PAD, y + QR + 14.],
                width - 2. * PAD,
            )
        } else {
            let x = PAD + QR + 32.;
            ([PAD, y], [x, y + (QR - PHONE_NOTES) / 2.], width - x - PAD)
        };
        if let Some(pixels) = &self.qr {
            parts.push(
                el().absolute(qr[0] * u, qr[1] * u)
                    .size(QR * u, QR * u)
                    .clip_rounded(16. * u)
                    .child(el().pixels(pixels).size(QR * u, QR * u)),
            );
        }
        let site = url.split('#').next().unwrap_or_default();
        let mut lines = vec![
            (
                if url.is_empty() {
                    "Opening the room…"
                } else {
                    "Scan to join"
                },
                ui::LARGE,
                false,
            ),
            ("Use the same Wi-Fi and your", ui::NOTE, false),
            ("phone’s camera.", ui::NOTE, false),
            (site, 18., true),
            ("", 8., false),
            (
                if peers.is_empty() {
                    "Waiting for phones…"
                } else {
                    "Connected phones"
                },
                ui::BODY,
                false,
            ),
        ];
        lines.extend(peers.iter().take(4).map(|peer| (peer.as_str(), 19., true)));
        let mut at = notes[1];
        for (text, size, quiet) in lines {
            if !text.is_empty() {
                let line = if quiet {
                    frame::muted(text, size, u)
                } else {
                    frame::ink(text, size, u)
                };
                let row = rune::row()
                    .absolute(notes[0] * u, at * u)
                    .size(room * u, size * LEADING * u)
                    .items_center();
                let row = if tall { row.justify_center() } else { row };
                parts.push(row.child(line.max_w(room * u).truncate()));
            }
            at += size * LEADING;
        }
        parts
    }
}

// Regenerate from the full, private room URL. Only the public part appears as text.
// Keep a four-module white quiet zone, even in dark themes.
fn qr_pixels(url: &str) -> Option<Pixels> {
    if url.is_empty() {
        return None;
    }
    let qr = qrcode::QrCode::new(url.as_bytes()).ok()?;
    let n = qr.width() + 8;
    let size = n * 8;
    let mut data = vec![255; size * size * 4];
    for y in 4..n - 4 {
        for x in 4..n - 4 {
            if qr[(x - 4, y - 4)] == qrcode::Color::Dark {
                for row in y * 8..y * 8 + 8 {
                    for pixel in data[(row * size + x * 8) * 4..][..32]
                        .as_chunks_mut::<4>()
                        .0
                    {
                        pixel[..3].fill(0);
                    }
                }
            }
        }
    }
    Some(Pixels::from_rgba(size as u32, size as u32, data))
}
