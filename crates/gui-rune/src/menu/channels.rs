//! Channel grid and clock dock, placed by [`Grid`].
use super::*;
use crate::theme;
use rune::{Shape, canvas};
use ui::motion;

/// Preserve all the 3:1 artwork. Extend the edge colours into a soft frame at
/// the top and bottom once on library refresh, shared with the large preview.
pub(super) fn banner(cache: &ImageCache, rgba: &[u8]) -> Image {
    const STRIDE: usize = 96 * 4;
    const PAD: usize = 10;
    let mut pixels = vec![0; (32 + 2 * PAD) * STRIDE];
    pixels[PAD * STRIDE..(PAD + 32) * STRIDE].copy_from_slice(rgba);
    for depth in 1..=PAD {
        let top = PAD - depth;
        let bottom = PAD + 31 + depth;
        for (row, near) in [(top, top + 1), (bottom, bottom - 1)] {
            for x in 0usize..96 {
                for c in 0..4 {
                    let sample = |x: usize| u16::from(pixels[near * STRIDE + x * 4 + c]);
                    let avg = sample(x.saturating_sub(depth))
                        + 2 * sample(x)
                        + sample((x + depth).min(95));
                    pixels[row * STRIDE + x * 4 + c] = (avg / 4) as u8;
                }
            }
        }
    }
    cache.rgba(96, (32 + 2 * PAD) as u32, pixels)
}

pub(super) fn tile(s: &State, slot: usize, u: f32, focused: bool) -> El {
    let colors = ui::channel_palette();
    let border = colors.frame;
    let frame = 2. * u;
    let (w, h) = ((ui::TILE_W - 4.) * u, (ui::TILE_H - 4.) * u);
    let face = el()
        .size(w, h)
        .absolute(frame, frame)
        .clip_rounded(ui::TILE_RADIUS * u - frame);
    let active = slot / s.pager.grid.get().per_page() == s.page();
    let face = if slot == 0 {
        face.child(s.pic(Picture::Disc).size(w, h))
            .fill(C::srgb(colors.face))
    } else if let Some(t) = s.tiles.get(slot - 1) {
        let top = C::srgb(colors.face);
        let bottom = C::srgb(colors.base);
        let art = match &s.banners[slot - 1] {
            Some(image) => {
                let art = el()
                    .size(w, h)
                    .pixels(image.pixels())
                    .children(super::moving::slot(s, slot - 1, [w, h], active));
                if motion::reduced() {
                    art
                } else {
                    // An off-centre pivot pans the image within its clip.
                    art.origin(0.25, 0.5)
                        .scale(if focused { 1.045 } else { 1. })
                        .scale_motion(motion::GLIDE)
                        .group_scale(if focused { 1. } else { 1.055 })
                        .group_motion(motion::GLIDE, motion::RISE)
                }
            }
            None => el()
                .size(w, h - if t.needs_build { 42. * u } else { 0. })
                .center()
                .child(
                    label(&t.name, ui::TILE_TEXT * u)
                        .max_w(w - 20. * u)
                        .wrap()
                        .max_lines(if t.needs_build { 2 } else { 3 }),
                ),
        };
        let art = if t.needs_build {
            art.key("pending")
        } else {
            // On the menu's first frames the games pop in one after another.
            let place = slot % s.pager.grid.get().per_page();
            motion::enter(
                art.key("ready"),
                rune::Transition::opacity().combined(rune::Transition::scale(0.86)),
                motion::POP.into(),
            )
            .enter_delay(if s.pager.settled || motion::reduced() {
                0.
            } else {
                place.min(16) as f32 * motion::STAGGER
            })
        };
        let mut face = face.fill(top).gradient(top, bottom);
        if s.pager.arrived {
            face = face.child(if t.unavailable.is_some() {
                art.opacity(0.5)
            } else {
                art
            });
        }
        if t.needs_build {
            // Adjacent grids stay mounted for sliding, but their loops should
            // never keep a resting page (or a hidden launch window) awake.
            #[cfg(not(target_arch = "wasm32"))]
            let active = active && !s.handoff.busy();
            face = face.child(building(t, u, active));
        }
        face
    } else {
        let mut empty = face.fill(C::srgb(colors.glass)).gradient(
            C::srgb(colors.glass),
            C::srgb(if theme::dark() { 0x1a1b1c } else { colors.base }),
        );
        if let Some(art) = &s.art {
            empty = empty.child(
                el().size(w, h)
                    .absolute(0., 0.)
                    .pixels_tile(art.image(Picture::Lines).pixels(), [4. * u, 4. * u]),
            );
        }
        empty.child(
            s.pic(Picture::Twin)
                .size(68. * u, 68. * u)
                .absolute(92. * u, 34. * u)
                .opacity(0.24),
        )
    };
    let empty = slot > s.tiles.len();
    ui::tile_frame(
        el().size(ui::TILE_W * u, ui::TILE_H * u)
            .radius(ui::TILE_RADIUS * u)
            .fill(C::srgb(border))
            .child(face),
        [w, h],
        empty,
        u,
    )
}

/// A building tile's spinner (eight dots, one lit, going round) and label, or the failed
/// note, over the bottom of the tile face (`a` is the tile's unit).
fn building(t: &Tile, a: f32, active: bool) -> El {
    let spinning = t.unavailable.is_none();
    let colors = ui::channel_palette();
    let mut row = el()
        .key("stage")
        .size(204. * a, 40. * a)
        .absolute(24. * a, 89. * a)
        .radius(20. * a);
    if spinning {
        let dots = ui::dots(a).key("spinner").absolute(12. * a, 8. * a);
        row = row
            .child(if active { motion::spinner(dots) } else { dots })
            .child(
                label(
                    if t.status.is_empty() {
                        "Building…"
                    } else {
                        &t.status
                    },
                    ui::CAPTION * a,
                )
                .max_w(149. * a)
                .truncate()
                .absolute(44. * a, if t.progress.is_some() { 6. * a } else { 9. * a }),
            );
        // A thin bar along the bottom when the stage knows how far it is.
        if let Some(progress) = t.progress {
            row = row.child(
                el().key("track")
                    .size(142. * a, 4. * a)
                    .absolute(44. * a, 29. * a)
                    .radius(1.5 * a)
                    .fill(C::srgb(colors.frame))
                    .child(
                        el().key("progress")
                            .h(4. * a)
                            .animated_width(142. * a * progress.clamp(0., 1.), motion::adjust())
                            .radius(1.5 * a)
                            .fill(C::srgb(colors.accent)),
                    ),
            );
        }
    } else {
        row = row
            .center()
            .child(label("Build failed", ui::CAPTION * a).color(C::srgb(colors.ink)));
    }
    row.fill(C::srgb(colors.face).alpha(0.96))
        .border(a, C::srgb(colors.frame))
}

/// The dock at any width: its ends and curves keep their shape and only the flat middle
/// stretches. A narrow window loses the flat start of each end and gets steeper curves.
fn dock(s: &State, grid: &Grid, w: f32) -> El {
    // Slices of the 1280 × 200 picture: a cut end, the curve, the flat middle.
    const END: [f32; 2] = [20., 210.];
    const CURVE: f32 = 230.;
    const FLAT: [f32; 2] = [440., 840.];
    let u = grid.u;
    let narrow = ((1280. - w / u) / 480.).clamp(0., 1.);
    let cut = END[0] * narrow;
    let end = END[1] - cut;
    let curve = CURVE + (90. - CURVE) * narrow;
    let mut bar = el().key("dock").size(w, 200. * u).absolute(0., grid.dock);
    let mid = (w / u - 2. * (end + curve)).max(1.);
    let slices = [
        (cut, END[1], end),
        (END[1], FLAT[0], curve),
        (FLAT[0], FLAT[1], mid),
        (FLAT[1], 1280. - END[1], curve),
        (1280. - END[1], 1280. - cut, end),
    ];
    let mut x = 0.;
    for (n, (from, to, width)) in slices.into_iter().enumerate() {
        // Whole points, so no seam shows between two slices.
        let (left, right) = ((x * u).round(), ((x + width) * u).round());
        x += width;
        let right = if n + 1 == slices.len() { w } else { right };
        let scale = (right - left) / (to - from);
        bar = bar.child(
            el().key(format!("dock-{n}"))
                .absolute(left, 0.)
                .size(right - left, 200. * u)
                .clip_rounded(0.)
                .child(
                    s.pic(Picture::Dock)
                        .absolute(-from * scale, 0.)
                        .size(1280. * scale, 200. * u),
                ),
        );
    }
    bar
}

/// The name of the tile under the pointer or the focus, in a balloon over the tile.
fn balloon(s: &State, grid: &Grid, w: f32) -> Option<El> {
    if s.pager.held {
        return None;
    }
    let first = s.page() * grid.per_page();
    let on_page = |key: Option<String>| {
        key.as_deref()
            .and_then(crate::focus::slot)
            .filter(|&slot| (first..first + grid.per_page()).contains(&slot))
    };
    let slot = on_page(crate::pointer::over()).or_else(|| on_page(s.focus.focused()))?;
    let name = match slot {
        0 => "Add a game",
        _ => &s.tiles.get(slot - 1)?.name,
    };
    let u = grid.u;
    let colors = ui::channel_palette();
    let [x, y, tw, _] = grid.slot(slot - first);
    let (bw, bh) = (400. * u, 58. * u);
    let left = (x + tw / 2. - bw / 2.).clamp(8. * u, (w - bw - 8. * u).max(8. * u));
    // The balloon's own shape follows its text, so the box around it takes no input.
    let bubble = ui::shadow(el().fill(C::srgb(colors.face)), 3., u)
        .h(44. * u)
        .radius(22. * u)
        .border(ui::BORDER * u, C::srgb(colors.accent))
        .center()
        .child(
            el().h(44. * u).center().ml(22. * u).mr(22. * u).child(
                label(name, ui::NOTE * u)
                    .color(C::srgb(colors.ink))
                    .max_w(350. * u)
                    .truncate(),
            ),
        );
    Some(
        motion::dialog(
            el().key(format!("balloon-{slot}"))
                .absolute(left, (y - 44. * u).max(s.head() + 4. * u))
                .size(bw, bh)
                .origin(0.5, 1.),
        )
        .child(el().size(bw, 44. * u).center().child(bubble)),
    )
}

pub(super) fn home(s: &State, mut root: El, w: f32, h: f32, band: Option<El>) -> El {
    let colors = ui::channel_palette();
    let accent = C::srgb(colors.accent);
    let face_top = C::srgb(colors.face);
    let grid = s.fit(w, h);
    let (u, dock) = (grid.u, grid.dock);
    let (page, pages, per_page) = (s.page(), s.pages(), grid.per_page());
    // Only the current page registers targets. Using one moving parent keeps all rows in
    // lockstep. A new layout is a new track: resizing places it, never slides it.
    let mut track = el()
        .key(format!("channels-{}x{}", grid.cols, grid.rows))
        .size(w, h)
        .absolute(0., 0.)
        .offset(s.pager.drag - page as f32 * grid.stride, 0.)
        .offset_motion(motion::pages(s.pager.held));
    let focus = s.focus.focused();
    let turning = |to: &str| crate::pointer::is_over(to);
    let from = s.pager.from.get().min(pages - 1);
    // The neighbours stay mounted for their slices, and the page left for the slide.
    for at in page.min(from).saturating_sub(1)..=(page.max(from) + 1).min(pages - 1) {
        let open = at == page;
        let near = if at < page {
            turning("previous-page") || turning("previous-slice")
        } else {
            turning("next-page") || turning("next-slice")
        };
        let mut tiles = el()
            .key(format!("grid-{at}"))
            .size(w, h)
            .absolute(at as f32 * grid.stride, 0.)
            .opacity(if open {
                1.
            } else if near {
                motion::NEAR
            } else {
                motion::PEEK
            })
            .opacity_motion(motion::adjust());
        for j in 0..per_page {
            let idx = at * per_page + j;
            let rect @ [x, y, tw, th] = grid.slot(j);
            let key = format!("slot{idx}");
            let focused = focus.as_deref() == Some(&key);
            let item = tile(s, idx, grid.tile, focused).absolute(x, y).key(key);
            if !open || idx > s.tiles.len() {
                tiles = tiles.child(item);
                continue;
            }
            let item = motion::zoom(
                motion::glow(item, [tw, th], ui::TILE_RADIUS * grid.tile, grid.tile),
                idx,
            );
            let item = if motion::reduced() {
                item
            } else {
                item.scale(if focused { 1.045 } else { 1. })
                    .scale_motion(motion::POP)
            };
            tiles = tiles.child(motion::tile(if idx == 0 {
                target(
                    s,
                    item,
                    "slot0",
                    rect,
                    "Add a game",
                    |s: &mut State, tx: &mut Tx| {
                        if s.menu.pick() {
                            return;
                        }
                        let extensions: Vec<&str> = s.menu.extensions().to_vec();
                        let options = rune::FileDialogOptions {
                            title: "Add a game".into(),
                            ..Default::default()
                        }
                        .filter("Game discs", &extensions);
                        tx.open_files(options, |s: &mut State, result, _| match result {
                            Ok(Some(files)) => s.add(files),
                            Ok(None) => {}
                            Err(error) => s.note(error.to_string()),
                        });
                    },
                )
            } else if let Some(t) = s.tiles.get(idx - 1) {
                let game = idx - 1;
                let item = item
                    .on_secondary_press(move |s: &mut State, _, _: &mut Tx| s.open_game(game))
                    .on_long_press(move |s: &mut State, _, _: &mut Tx| s.open_game(game));
                target(
                    s,
                    item,
                    format!("slot{idx}"),
                    rect,
                    &t.name,
                    // A ready game starts on click; a building or failed one opens its page.
                    move |s: &mut State, _: &mut Tx| {
                        if s.tiles
                            .get(game)
                            .is_some_and(|t| !t.needs_build && t.unavailable.is_none())
                        {
                            s.start(game);
                        } else {
                            s.open_game(game);
                        }
                    },
                )
            } else {
                item
            }));
        }
        track = track.child(tiles);
    }
    // Everything above the dock takes the swipe; a tile under it keeps a plain press.
    let mut channels = el()
        .key("pages")
        .size(w, dock)
        .absolute(0., 0.)
        .child(
            el().key("lean")
                .size(w, dock)
                .absolute(0., 0.)
                .live_offset(s.pager.lean.smooth(motion::PAGE))
                .child(track),
        )
        .on_drag(|s: &mut State, drag: &mut Drag, tx: &mut Tx| {
            if !motion::reduced() {
                tx.animated();
            }
            match drag.phase {
                Phase::Down => {}
                Phase::Move => s.pull(drag.dx),
                Phase::Up if drag.cancelled() => s.release(0., 0.),
                Phase::Up => s.release(drag.dx, drag.velocity()[0]),
            }
        })
        .claims_drag_axis(true)
        .touch_drag_axis(true);
    let (top, tall) = (grid.top, grid.bottom() - grid.top);
    for forward in [false, true] {
        if if forward {
            page + 1 == pages
        } else {
            page == 0
        } {
            continue;
        }
        let (name, arrow, slice) = if forward {
            ("Next page", "next-page", "next-slice")
        } else {
            ("Previous page", "previous-page", "previous-slice")
        };
        // The visible slice of the next page turns to it too.
        channels = channels.child(
            pressable(
                el().size(grid.slice, tall)
                    .absolute(if forward { w - grid.slice } else { 0. }, top),
                slice,
                name,
                move |s: &mut State, _: &mut Tx| s.turn(forward),
            )
            .key(slice),
        );
        let x = if forward {
            w - grid.arrow()
        } else {
            grid.arrow()
        };
        let picture = s
            .pic(Picture::Arrow)
            .size(40. * u, 70. * u)
            .absolute(x - 20. * u, top + tall / 2. - 35. * u)
            .rotate(if forward { 0. } else { std::f32::consts::PI });
        channels = channels.child(motion::arrow(
            pressable(
                ui::interactive(picture),
                arrow,
                name,
                move |s: &mut State, _: &mut Tx| s.turn(forward),
            )
            .key(arrow),
        ));
    }
    if let Some(balloon) = balloon(s, &grid, w) {
        channels = channels.child(balloon);
    }
    root = root.child(channels).children(band).on_wheel(
        |s: &mut State, event: rune::WheelEvent, tx: &mut Tx| {
            let Some(scroll) = wheel::feed(&event, true) else {
                tx.live_only();
                return true;
            };
            if !motion::reduced() {
                tx.animated();
            }
            match scroll {
                Scroll::Drag(travel) => s.pull(travel),
                Scroll::Settle(travel, speed) => s.release(travel, speed),
                Scroll::Turn(forward) => s.turn(forward),
            }
            true
        },
    );
    if let Some(text) = s
        .busy
        .as_deref()
        .or_else(|| s.tiles.is_empty().then(|| s.menu.empty_text()))
    {
        let y = (s.head() + grid.top - ui::NOTE * 1.35 * u) / 2.;
        root = root.child(ui::centered(text, ui::NOTE, w, y, u).key("notice"));
    }
    root = root.child(self::dock(s, &grid, w));
    // The buttons sit in the dock's round ends, whatever its width.
    let edge = 116. - 20. * ((1280. - w / u) / 480.).clamp(0., 1.);
    let options_rect = [(edge - 62.) * u, dock + 33. * u, 128. * u, 128. * u];
    let options = s
        .pic(Picture::Options)
        .absolute(options_rect[0], options_rect[1])
        .size(128. * u, 128. * u)
        .help("Options");
    root = root.child(target(
        s,
        motion::round(options, u),
        "options",
        options_rect,
        "Options",
        |s: &mut State, _: &mut Tx| s.open_settings(),
    ));
    let mail_rect = [w - (edge + 62.) * u, dock + 33. * u, 128. * u, 128. * u];
    let mut mail = s
        .pic(Picture::Mail)
        .size(128. * u, 128. * u)
        .absolute(mail_rect[0], mail_rect[1]);
    if s.unread > 0 {
        mail = mail.child(
            el().size(35. * u, 35. * u)
                .absolute(88. * u, 0.)
                .radius(18. * u)
                .fill(accent)
                .border(2. * u, face_top)
                .center()
                .child(
                    label(s.unread.min(9).to_string(), ui::NOTE * u)
                        .color(C::srgb(colors.bar_base)),
                ),
        );
    }
    root = root.child(target(
        s,
        motion::round(mail, u),
        "mail",
        mail_rect,
        "Message board",
        |s: &mut State, _: &mut Tx| {
            s.unread = 0;
            s.show(Screen::Messages);
        },
    ));
    // Clear of the button, and of the date in a narrow window.
    let folders = 236. - 32. * ((1280. - w / u) / 480.).clamp(0., 1.);
    let folders_rect = [folders * u, dock + 77. * u, 58. * u, 74. * u];
    root = root.child(target(
        s,
        s.pic(Picture::Sd)
            .help("Save data")
            .size(58. * u, 74. * u)
            .absolute(folders_rect[0], folders_rect[1]),
        "folders",
        folders_rect,
        "Save data",
        |s: &mut State, _: &mut Tx| s.open_saves(),
    ));

    // The page indicator: a dot a page, the open one stretched and lit. A long library's
    // dots close up to stay between the dock's ends.
    let room = w - 2. * (folders + 58. + 16.) * u;
    let pitch = (28. * u).min(room / pages as f32);
    for p in 0..pages {
        let open = p == page;
        root = root.child(control(
            el().key(format!("dot-{p}"))
                .size(pitch, 28. * u)
                .absolute(
                    w / 2. + (p as f32 - pages as f32 / 2.) * pitch,
                    dock + 163. * u,
                )
                .center()
                .child(
                    el().h(10. * u)
                        .animated_width(
                            if open { 22. * u } else { 10. * u }.min(pitch),
                            motion::adjust(),
                        )
                        .radius(5. * u)
                        .fill(if open { accent } else { C::srgb(colors.frame) }),
                ),
            &format!("Page {}", p + 1),
            move |s: &mut State| s.go_to_page(p),
        ));
    }
    root.child(clock(s.colon, w, dock, u).key("clock"))
}

/// Where the clock's parts stand, in units from the left of the first digit's place.
struct Face {
    /// The left edge of the first lit segment.
    left: f32,
    /// The right edge of the last digit, or of AM and PM.
    right: f32,
}

const DIGITS: [f32; 4] = [0., 40., 94., 134.];
/// Between the two pairs of digits.
const COLON: f32 = 84.;
const DIGIT_W: f32 = 34.;
/// A one lights only the right-hand segments.
const ONE: f32 = 27.;
/// AM and PM stand this far from the digits, and are this wide.
const HALF: f32 = 178.;
const HALF_W: [f32; 2] = [32.5, 31.];

impl Face {
    /// The edges change only with the hour: every digit reaches the right of its place.
    fn new(hour: u32, half: Option<bool>) -> Self {
        let first = if half.is_some() && hour < 10 {
            (DIGITS[1], hour)
        } else {
            (DIGITS[0], hour / 10)
        };
        Face {
            left: first.0 + if first.1 == 1 { ONE } else { 0. },
            right: match half {
                Some(pm) => HALF + HALF_W[usize::from(pm)],
                None => DIGITS[3] + DIGIT_W,
            },
        }
    }

    fn middle(&self) -> f32 {
        (self.left + self.right) / 2.
    }
}

/// Seven bevelled segments per digit, in clockwise order from the top,
/// with the centre bar last. The time stays sharp at any display scale.
fn clock(colon: bool, w: f32, dock: f32, u: f32) -> El {
    const MASKS: [u8; 10] = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f];
    let now = crate::clock::now();
    let full = crate::clock::full();
    let hour = if full {
        now.hour
    } else {
        (now.hour + 11) % 12 + 1
    };
    let dark = theme::dark();
    let face = Face::new(hour, (!full).then_some(now.hour >= 12));
    // What shows is centred, not the places it stands in.
    let left = w / 2. - face.middle() * u;
    let ink = C::srgb(if dark { 0xc6cace } else { 0x97989a });
    let mut shape = Shape::new();
    let horizontal = [[1., 0.], [33., 0.], [26., 7.], [8., 7.]];
    let vertical = [[0., 2.], [7., 9.], [7., 23.], [3.5, 26.5], [0., 23.]];
    let middle = [
        [4., 28.],
        [8., 24.5],
        [26., 24.5],
        [30., 28.],
        [26., 31.5],
        [8., 31.5],
    ];
    let segment = |x: f32, points: &[[f32; 2]], flip_x: bool, flip_y: bool| {
        points
            .iter()
            .map(|&[px, py]| {
                [
                    (x + if flip_x { DIGIT_W - px } else { px }) * u,
                    (if flip_y { ui::CLOCK - py } else { py }) * u,
                ]
            })
            .collect::<Vec<_>>()
    };
    for (i, digit) in [hour / 10, hour % 10, now.minute / 10, now.minute % 10]
        .into_iter()
        .enumerate()
    {
        if i == 0 && digit == 0 && !full {
            continue;
        }
        for bit in 0..7 {
            if MASKS[digit as usize] & (1 << bit) == 0 {
                continue;
            }
            let points: &[[f32; 2]] = match bit {
                0 | 3 => &horizontal,
                6 => &middle,
                _ => &vertical,
            };
            shape = shape.fill(
                segment(
                    DIGITS[i],
                    points,
                    matches!(bit, 1 | 2),
                    matches!(bit, 2..=4),
                ),
                ink,
            );
        }
    }
    let digits = canvas(shape)
        .key("clock-digits")
        .size(168. * u, ui::CLOCK * u)
        .absolute(left, 6. * u);
    let mut clock = el().size(w, 160. * u).absolute(0., dock).child(digits);
    for y in [19., 41.] {
        clock = clock.child(
            el().size(7. * u, 7. * u)
                .radius(3.5 * u)
                .fill(ink)
                .opacity(if colon { 1. } else { 0.12 })
                .absolute(left + (COLON - 3.5) * u, y * u),
        );
    }
    if !full {
        clock = clock.child(
            label(if now.hour < 12 { "AM" } else { "PM" }, ui::NOTE * u)
                .color(ink)
                .key("clock-half")
                .absolute(left + HALF * u, 40. * u),
        );
    }
    clock.child(el().size(w, 66. * u).absolute(0., 82. * u).center().child(
        label(now.day_label(), 48. * u).color(C::srgb(if dark {
            ui::palette().muted
        } else {
            0x838488
        })),
    ))
}
